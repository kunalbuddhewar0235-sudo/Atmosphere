#pragma once

#include "peanuts_vram_memory_ffi.h"

#include <atomic>
#include <cstdint>
#include <memory>
#include <vector>

namespace peanuts::vulkan {

inline constexpr uint64_t kDefaultVramBudgetBytes = 1'395'864'371ULL;
inline constexpr uint32_t kDefaultVramSoftLimitPercent = 80;

class VramMemoryManager {
public:
    explicit VramMemoryManager(
        uint64_t budgetBytes = kDefaultVramBudgetBytes,
        uint32_t softLimitPercent = kDefaultVramSoftLimitPercent)
        : handle_(peanuts_vram_manager_create(budgetBytes, softLimitPercent)) {}

    ~VramMemoryManager() {
        if (handle_) peanuts_vram_manager_destroy(handle_);
    }

    VramMemoryManager(const VramMemoryManager&) = delete;
    VramMemoryManager& operator=(const VramMemoryManager&) = delete;

    bool valid() const { return handle_ != nullptr; }

    uint64_t allocateId() {
        const uint64_t id = nextAllocationId_.fetch_add(1, std::memory_order_relaxed);
        return id == 0 ? 0 : id;
    }

    int32_t track(uint64_t id, uint64_t bytes, uint64_t lastUseSerial, bool pinned) {
        if (!handle_) return PEANUTS_VRAM_STATUS_INVALID_ARGUMENT;
        return peanuts_vram_manager_track(handle_, id, bytes, lastUseSerial, pinned ? 1u : 0u);
    }

    int32_t touch(uint64_t id, uint64_t lastUseSerial) {
        if (!handle_) return PEANUTS_VRAM_STATUS_INVALID_ARGUMENT;
        return peanuts_vram_manager_touch(handle_, id, lastUseSerial);
    }

    int32_t setPinned(uint64_t id, bool pinned) {
        if (!handle_) return PEANUTS_VRAM_STATUS_INVALID_ARGUMENT;
        return peanuts_vram_manager_set_pinned(handle_, id, pinned ? 1u : 0u);
    }

    int32_t commitEviction(uint64_t id, uint64_t completedSubmissionSerial) {
        if (!handle_) return PEANUTS_VRAM_STATUS_INVALID_ARGUMENT;
        return peanuts_vram_manager_commit_eviction(handle_, id, completedSubmissionSerial);
    }

    int32_t forget(uint64_t id) {
        if (!handle_) return PEANUTS_VRAM_STATUS_INVALID_ARGUMENT;
        return peanuts_vram_manager_forget(handle_, id);
    }

    int32_t planEviction(uint64_t additionalBytes,
                         uint64_t completedSubmissionSerial,
                         std::vector<uint64_t>& allocationIds,
                         uint64_t& projectedAfterBytes,
                         uint32_t& flags) const {
        if (!handle_) return PEANUTS_VRAM_STATUS_INVALID_ARGUMENT;
        return plan(false, additionalBytes, completedSubmissionSerial,
                    allocationIds, projectedAfterBytes, flags);
    }

    int32_t planTrim(uint64_t targetBytes,
                     uint64_t completedSubmissionSerial,
                     std::vector<uint64_t>& allocationIds,
                     uint64_t& projectedAfterBytes,
                     uint32_t& flags) const {
        if (!handle_) return PEANUTS_VRAM_STATUS_INVALID_ARGUMENT;
        return plan(true, targetBytes, completedSubmissionSerial,
                    allocationIds, projectedAfterBytes, flags);
    }

    bool stats(VramManagerStatsFfi& output) const {
        return handle_ &&
            peanuts_vram_manager_get_stats(handle_, &output) == PEANUTS_VRAM_STATUS_OK;
    }

private:
    int32_t plan(bool trim, uint64_t amount, uint64_t completedSubmissionSerial,
                 std::vector<uint64_t>& allocationIds,
                 uint64_t& projectedAfterBytes, uint32_t& flags) const {
        allocationIds.clear();
        size_t required = 0;
        projectedAfterBytes = 0;
        flags = 0;
        const auto invoke = [&](uint64_t* ids, size_t capacity, size_t* count) {
            return trim
                ? peanuts_vram_manager_plan_trim(handle_, amount,
                    completedSubmissionSerial, ids, capacity, count,
                    &projectedAfterBytes, &flags)
                : peanuts_vram_manager_plan_eviction(handle_, amount,
                    completedSubmissionSerial, ids, capacity, count,
                    &projectedAfterBytes, &flags);
        };
        int32_t status = invoke(nullptr, 0, &required);
        if (status != PEANUTS_VRAM_STATUS_BUFFER_TOO_SMALL) {
            return status;
        }
        try {
            allocationIds.resize(required);
        } catch (...) {
            allocationIds.clear();
            return PEANUTS_VRAM_STATUS_INVALID_ARGUMENT;
        }
        status = invoke(allocationIds.data(), allocationIds.size(), &required);
        if (status != PEANUTS_VRAM_STATUS_EVICTION_REQUIRED &&
            status != PEANUTS_VRAM_STATUS_HARD_LIMIT_BLOCKED &&
            status != PEANUTS_VRAM_STATUS_OK) {
            allocationIds.clear();
        }
        return status;
    }

    VramManagerOpaque* handle_ = nullptr;
    std::atomic<uint64_t> nextAllocationId_{1};
};

using SharedVramMemoryManager = std::shared_ptr<VramMemoryManager>;

} // namespace peanuts::vulkan
