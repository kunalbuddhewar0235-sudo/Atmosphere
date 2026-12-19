#include "static_elf64_aarch64_loader.h"
#include "peanuts_rust_core_ffi.h"

#include <array>
#include <cstring>
#include <limits>
#include <new>
#include <vector>

namespace peanuts::runtime {
namespace {
constexpr uint32_t kPfExecute = 1;
constexpr uint32_t kPfWrite = 2;
constexpr uint32_t kPfRead = 4;

void fail(std::string* error, const char* message) noexcept {
    if (!error) return;
    try {
        *error = message;
    } catch (...) {
        // Diagnostic reporting must never escape the loader boundary.
    }
}

const char* rustPlanErrorMessage(int32_t status) noexcept {
    switch (status) {
        case 1: return "invalid ELF load-plan input";
        case 2: return "invalid ELF image size";
        case 3: return "expected ELF64 little-endian version 1";
        case 4: return "unsupported ELF type, machine, or header layout";
        case 5: return "invalid program-header count";
        case 6: return "program-header table is out of bounds";
        case 7: return "dynamic, interpreter, TLS, or executable-stack segments are unsupported";
        case 8: return "invalid or unsafe PT_LOAD flags/sizes";
        case 9: return "PT_LOAD range, alignment, or file bounds invalid";
        case 10: return "PT_LOAD page range overflow";
        case 11: return "ELF image exceeds mapped-memory budget";
        case 12: return "overlapping PT_LOAD page mappings are unsupported";
        case 13: return "missing loadable segment or executable aligned entry point";
        case 14: return "ELF image overlaps reserved guest stack";
        case 15: return "guest address-space budget is insufficient";
        case 16: return "allocation failed while validating ELF image";
        default: return "Rust ELF load-plan validation failed";
    }
}

class MappingRollback {
public:
    MappingRollback(peanuts::cpu::MappedGuestAddressSpace& memory, size_t capacity)
        : memory_(memory) {
        // Reserve the full journal before the first address-space change.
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
        std::array<PeanutsElfLoadSegmentFfi, 16> segments{};
        PeanutsElfLoadPlanFfi plan{};
        const int32_t status = peanuts_elf64_aarch64_build_load_plan(
            image, imageSize, static_cast<uint64_t>(memory.budgetBytes()),
            segments.data(), segments.size(), &plan);
        if (status != 0) {
            fail(error, rustPlanErrorMessage(status));
            return false;
        }
        if (plan.segment_count == 0 || plan.segment_count > segments.size() ||
            plan.stack_size == 0 ||
            plan.mapped_image_bytes > std::numeric_limits<size_t>::max() ||
            plan.stack_size > std::numeric_limits<size_t>::max()) {
            fail(error, "Rust returned an invalid ELF load plan");
            return false;
        }
        if (memory.mappedBytes() != 0 || memory.mappingCount() != 0) {
            fail(error, "guest address space is not empty");
            return false;
        }

        // Mapping remains in the platform adapter because MappedGuestAddressSpace
        // owns the process budget, lazy backing pages and lifecycle accounting.
        // Rust has already validated every guest address, file range and flag.
        MappingRollback rollback(memory, static_cast<size_t>(plan.segment_count) + 1u);
        for (uint32_t index = 0; index < plan.segment_count; ++index) {
            const auto& segment = segments[index];
            if (segment.page_end <= segment.page_base ||
                segment.page_end - segment.page_base > std::numeric_limits<size_t>::max() ||
                segment.file_offset > imageSize ||
                segment.file_size > imageSize - static_cast<size_t>(segment.file_offset) ||
                segment.file_size > segment.memory_size ||
                segment.virtual_address < segment.page_base ||
                segment.virtual_address - segment.page_base >
                    segment.page_end - segment.page_base ||
                segment.memory_size >
                    segment.page_end - segment.virtual_address) {
                fail(error, "Rust returned an out-of-range ELF segment descriptor");
                return false;
            }

            const size_t span = static_cast<size_t>(segment.page_end - segment.page_base);
            const size_t destinationOffset =
                static_cast<size_t>(segment.virtual_address - segment.page_base);
            std::vector<uint8_t> bytes(span, 0);
            if (segment.file_size != 0) {
                std::memcpy(bytes.data() + destinationOffset,
                            image + static_cast<size_t>(segment.file_offset),
                            static_cast<size_t>(segment.file_size));
            }

            auto permissions = peanuts::cpu::GuestMemoryPermission::None;
            if ((segment.flags & kPfRead) != 0)
                permissions = permissions | peanuts::cpu::GuestMemoryPermission::Read;
            if ((segment.flags & kPfWrite) != 0)
                permissions = permissions | peanuts::cpu::GuestMemoryPermission::Write;
            if ((segment.flags & kPfExecute) != 0)
                permissions = permissions | peanuts::cpu::GuestMemoryPermission::Execute;
            if (!memory.map(segment.page_base, span, permissions, bytes.data())) {
                fail(error, "failed to map Rust-validated PT_LOAD segment");
                return false;
            }
            rollback.record(segment.page_base);
        }

        if (plan.stack_base > std::numeric_limits<uint64_t>::max() - plan.stack_size ||
            plan.stack_size > std::numeric_limits<size_t>::max()) {
            fail(error, "Rust returned an invalid guest stack range");
            return false;
        }
        if (!memory.map(
                plan.stack_base, static_cast<size_t>(plan.stack_size),
                peanuts::cpu::GuestMemoryPermission::Read |
                    peanuts::cpu::GuestMemoryPermission::Write)) {
            fail(error, "failed to map guest stack");
            return false;
        }
        rollback.record(plan.stack_base);
        rollback.commit();

        result.entryPoint = plan.entry_point;
        result.stackPointer =
            (plan.stack_base + plan.stack_size) & ~uint64_t{15};
        result.segmentCount = plan.segment_count;
        result.mappedImageBytes = static_cast<size_t>(plan.mapped_image_bytes);
        if (error) {
            try {
                error->clear();
            } catch (...) {
                // Success does not depend on diagnostic cleanup.
            }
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
