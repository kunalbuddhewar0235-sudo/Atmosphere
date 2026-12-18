#pragma once

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct VramManagerOpaque VramManagerOpaque;

typedef struct VramManagerStatsFfi {
    uint64_t budget_bytes;
    uint64_t soft_limit_bytes;
    uint64_t used_bytes;
    uint64_t allocation_count;
} VramManagerStatsFfi;

enum PeanutsVramManagerStatus {
    PEANUTS_VRAM_STATUS_OK = 0,
    PEANUTS_VRAM_STATUS_EVICTION_REQUIRED = 1,
    PEANUTS_VRAM_STATUS_HARD_LIMIT_BLOCKED = 2,
    PEANUTS_VRAM_STATUS_BUFFER_TOO_SMALL = 3,
    PEANUTS_VRAM_STATUS_INVALID_ARGUMENT = -1,
    PEANUTS_VRAM_STATUS_DUPLICATE_ID = -2,
    PEANUTS_VRAM_STATUS_NOT_FOUND = -3,
    PEANUTS_VRAM_STATUS_HARD_CAP_EXCEEDED = -4,
    PEANUTS_VRAM_STATUS_UNSAFE_EVICTION = -5
};

VramManagerOpaque* peanuts_vram_manager_create(uint64_t budget_bytes,
                                                uint32_t soft_limit_percent);
VramManagerOpaque* peanuts_vram_manager_create_default(void);
void peanuts_vram_manager_destroy(VramManagerOpaque* manager);
uint64_t peanuts_vram_manager_allocate_id(VramManagerOpaque* manager);
int32_t peanuts_vram_manager_track(VramManagerOpaque* manager,
                                   uint64_t allocation_id, uint64_t bytes,
                                   uint64_t last_use_serial, uint32_t pinned);
int32_t peanuts_vram_manager_touch(VramManagerOpaque* manager,
                                   uint64_t allocation_id,
                                   uint64_t last_use_serial);
int32_t peanuts_vram_manager_set_pinned(VramManagerOpaque* manager,
                                        uint64_t allocation_id,
                                        uint32_t pinned);
int32_t peanuts_vram_manager_commit_eviction(VramManagerOpaque* manager,
                                              uint64_t allocation_id,
                                              uint64_t completed_submission_serial);
int32_t peanuts_vram_manager_forget(VramManagerOpaque* manager,
                                    uint64_t allocation_id);
int32_t peanuts_vram_manager_plan_eviction(VramManagerOpaque* manager,
                                           uint64_t additional_bytes,
                                           uint64_t completed_submission_serial,
                                           uint64_t* output_ids,
                                           size_t output_capacity,
                                           size_t* out_count,
                                           uint64_t* out_projected_after_bytes,
                                           uint32_t* out_flags);
int32_t peanuts_vram_manager_plan_trim(VramManagerOpaque* manager,
                                       uint64_t target_bytes,
                                       uint64_t completed_submission_serial,
                                       uint64_t* output_ids,
                                       size_t output_capacity,
                                       size_t* out_count,
                                       uint64_t* out_projected_after_bytes,
                                       uint32_t* out_flags);
int32_t peanuts_vram_manager_get_stats(VramManagerOpaque* manager,
                                       VramManagerStatsFfi* output);

#ifdef __cplusplus
}
#endif
