#pragma once

#include <cstddef>
#include <cstdint>

// Stable C ABI boundary between the existing C++ Android runtime and Rust.
// Keep signatures/layouts in sync with rust/peanuts-graphics-core/src.
extern "C" {
std::uint32_t peanuts_rust_core_abi_version() noexcept;
std::int32_t peanuts_rust_core_self_check() noexcept;

// Trusted renderer-only bridge to Rust-owned Vulkan buffer memory. The
// VkInstance/VkPhysicalDevice/VkDevice are borrowed from the existing C++
// renderer; Rust never creates or destroys these dispatchable objects.
struct PeanutsRustGpuAllocation {
    std::uint32_t abi_version;
    std::int32_t status;
    std::uint64_t resource_id;
    std::uint64_t gpu_virtual_address;
    std::uint64_t byte_len;
    std::uint64_t allocation_size;
    std::uint32_t generation;
    std::uint8_t access;
    std::uint8_t reserved[3];
    std::uint64_t buffer_handle;
};
static_assert(sizeof(PeanutsRustGpuAllocation) == 56,
              "Rust GPU allocation ABI size mismatch");
static_assert(offsetof(PeanutsRustGpuAllocation, buffer_handle) == 48,
              "Rust GPU allocation ABI offset mismatch");

struct PeanutsTitleGuestGpuBufferIdentity {
    std::uint32_t memory_handle;
    std::uint32_t reserved;
    std::uint64_t allocation_generation;
    std::uint64_t allocation_offset;
    std::uint64_t content_revision;
};
static_assert(sizeof(PeanutsTitleGuestGpuBufferIdentity) == 32,
              "Rust title GPU buffer identity ABI size mismatch");
static_assert(offsetof(PeanutsTitleGuestGpuBufferIdentity, allocation_generation) == 8,
              "Rust title GPU buffer identity generation offset mismatch");
static_assert(offsetof(PeanutsTitleGuestGpuBufferIdentity, allocation_offset) == 16,
              "Rust title GPU buffer identity offset mismatch");
static_assert(offsetof(PeanutsTitleGuestGpuBufferIdentity, content_revision) == 24,
              "Rust title GPU buffer identity revision offset mismatch");

// Keep the C++ renderer-wide VRAM budget aware of Rust Vulkan pool slack.
std::uint64_t peanuts_rust_gpu_memory_pool_reserve_for_budget(
    std::uint64_t total_budget_bytes) noexcept;
std::int32_t peanuts_rust_gpu_memory_context_create(
    void* instance,
    void* physical_device,
    void* device,
    std::uint64_t gpu_va_base,
    std::uint32_t page_size,
    std::uint64_t page_count,
    std::uint64_t budget_bytes,
    void** output_context) noexcept;
std::int32_t peanuts_rust_gpu_memory_allocate(
    void* context,
    const std::uint8_t* bytes,
    std::uint64_t byte_len,
    std::uint64_t alignment,
    std::uint8_t access,
    PeanutsRustGpuAllocation* output) noexcept;
// Snapshot one readable range directly from the persistent title's Rust-owned
// guest address space, then allocate/upload it through the same Rust Vulkan manager.
std::int32_t peanuts_rust_gpu_memory_allocate_from_title_session(
    void* context,
    std::uint64_t session_handle,
    std::uint64_t guest_address,
    std::uint64_t byte_len,
    std::uint64_t alignment,
    std::uint8_t access,
    PeanutsRustGpuAllocation* output,
    std::uint64_t* output_content_revision) noexcept;
// Resolve a mapped Tegra guest GPU VA in this exact authenticated title,
// then upload directly from its GuestMemory range into Rust-owned VkBuffer memory.
std::int32_t peanuts_rust_gpu_memory_allocate_from_title_gpu_va(
    void* context,
    std::uint64_t session_handle,
    std::uint64_t guest_gpu_va,
    std::uint32_t expected_memory_handle,
    std::uint64_t expected_allocation_generation,
    std::uint64_t expected_allocation_offset,
    std::uint64_t byte_len,
    std::uint64_t alignment,
    std::uint8_t access,
    PeanutsRustGpuAllocation* output,
    std::uint64_t* output_content_revision) noexcept;
std::int32_t peanuts_rust_gpu_memory_read(
    void* context,
    const PeanutsRustGpuAllocation* allocation,
    std::uint64_t offset,
    std::uint8_t* output,
    std::size_t output_size) noexcept;
std::int32_t peanuts_rust_gpu_memory_prepare_submission(
    void* context,
    std::uint64_t serial,
    const std::uint64_t* resource_ids,
    std::size_t resource_count,
    const std::uint64_t* gpu_write_resource_ids,
    std::size_t gpu_write_count) noexcept;
std::int32_t peanuts_rust_gpu_memory_commit_submission(
    void* context,
    std::uint64_t serial) noexcept;
std::int32_t peanuts_rust_gpu_memory_cancel_submission(
    void* context,
    std::uint64_t serial,
    std::uint64_t* output_completed_watermark) noexcept;
std::int32_t peanuts_rust_gpu_memory_complete_submission(
    void* context,
    std::uint64_t serial,
    std::uint64_t* output_completed_watermark) noexcept;
std::int32_t peanuts_rust_gpu_memory_complete_all_after_device_idle(
    void* context,
    std::uint64_t* output_completed_watermark) noexcept;
std::int32_t peanuts_rust_gpu_memory_release(
    void* context,
    const PeanutsRustGpuAllocation* allocation) noexcept;
std::int32_t peanuts_rust_gpu_memory_context_abandon_after_device_idle(
    void* context) noexcept;
std::int32_t peanuts_rust_gpu_memory_context_abandon_after_device_loss(
    void* context) noexcept;
std::int32_t peanuts_rust_gpu_memory_context_destroy(
    void* context) noexcept;

// Rust-owned random-access NSP/XCI inspection. The caller transfers ownership
// of a duplicated file descriptor; Rust closes it on every return path.
struct PeanutsPackageInspectionReport {
    std::uint32_t abi_version;
    std::int32_t status;
    std::uint32_t format;
    std::uint32_t reserved;
    std::uint64_t source_size_bytes;
    std::uint64_t entry_count;
    std::uint64_t nca_count;
    std::uint64_t data_region_size_bytes;
    std::uint64_t root_partition_count;
    std::uint64_t secure_entry_count;
    std::uint64_t secure_nca_count;
    std::uint64_t root_hashes_verified;
    std::uint64_t secure_hashes_verified;
    std::uint64_t root_hash_bytes_verified;
    std::uint64_t secure_hash_bytes_verified;
};
static_assert(sizeof(PeanutsPackageInspectionReport) == 104,
              "Rust package-inspection report ABI layout mismatch");
std::int32_t peanuts_package_inspect_owned_fd(
    std::int32_t owned_fd,
    PeanutsPackageInspectionReport* output) noexcept;

// Persistent Rust-owned authenticated NSP title sessions. The package
// descriptor is transferred to Rust; key byte arrays are borrowed synchronously.
struct PeanutsTitleSessionCreateReport {
    // Android-approved initial resident host-backing allowance, not the logical
    // Switch title ApplicationPool cap. See PeanutsGuestMemoryBudgetReport.
    std::uint32_t abi_version;
    std::int32_t status;
    std::uint64_t session_handle;
    std::uint64_t program_id;
    std::uint64_t entry_point;
    std::uint64_t guest_memory_budget_bytes;
};
static_assert(sizeof(PeanutsTitleSessionCreateReport) == 40,
              "Rust title-session create report ABI layout mismatch");

struct PeanutsTitleSessionMemoryPressureReport {
    std::uint32_t abi_version;
    std::int32_t status;
    std::int32_t budget_status;
    std::uint32_t reserved;
    std::uint64_t released_cached_bytes;
    std::uint64_t previous_budget_bytes;
    std::uint64_t requested_budget_bytes;
    std::uint64_t applied_budget_bytes;
    std::uint64_t committed_bytes;
};
static_assert(sizeof(PeanutsTitleSessionMemoryPressureReport) == 56,
              "Rust title memory-pressure report ABI size mismatch");
static_assert(offsetof(PeanutsTitleSessionMemoryPressureReport, applied_budget_bytes) == 40,
              "Rust title memory-pressure report offset mismatch");

struct PeanutsTitleSessionZstdRecompressionReport {
    std::uint32_t abi_version;
    std::int32_t status;
    std::uint32_t pages_examined;
    std::uint32_t pages_recompressed;
    std::uint64_t bytes_reclaimed;
    std::uint64_t reserved;
};
static_assert(sizeof(PeanutsTitleSessionZstdRecompressionReport) == 32,
              "Rust Zstandard recompression report ABI size mismatch");

struct PeanutsGuestMemoryBudgetReport {
    // guest_memory_budget_bytes is the resident backing allowance from the
    // current Android sample. effective/absolute caps are the Switch ApplicationPool.
    std::uint32_t abi_version;
    std::int32_t status;
    std::uint64_t total_memory_bytes;
    std::uint64_t available_memory_bytes;
    std::uint64_t host_reserve_bytes;
    std::uint64_t guest_memory_budget_bytes;
    std::uint64_t effective_cap_bytes;
    std::uint64_t absolute_cap_bytes;
    std::uint32_t flags;
    std::uint32_t reserved;
};
static_assert(sizeof(PeanutsGuestMemoryBudgetReport) == 64,
              "Rust guest-memory budget report ABI size mismatch");
static_assert(offsetof(PeanutsGuestMemoryBudgetReport, host_reserve_bytes) == 24,
              "Rust guest-memory budget reserve offset mismatch");
static_assert(offsetof(PeanutsGuestMemoryBudgetReport, flags) == 56,
              "Rust guest-memory budget flags offset mismatch");

struct PeanutsTitleSessionStepReport {
    std::uint32_t abi_version;
    std::int32_t status;
    std::uint32_t process_state;
    std::uint32_t disposition;
    std::uint64_t thread_id;
    std::uint64_t program_id;
    std::uint64_t entry_point;
    std::uint64_t slices_completed;
    std::uint32_t requeued;
    std::uint32_t reserved;
};
static_assert(sizeof(PeanutsTitleSessionStepReport) == 56,
              "Rust title-session step report ABI layout mismatch");

struct PeanutsTitleGpuMemoryObjectIdentity {
    std::uint32_t memory_handle;
    std::uint32_t reserved;
    std::uint64_t generation;
};
static_assert(sizeof(PeanutsTitleGpuMemoryObjectIdentity) == 16,
              "Rust title GPU-memory identity ABI size mismatch");
static_assert(offsetof(PeanutsTitleGpuMemoryObjectIdentity, generation) == 8,
              "Rust title GPU-memory identity ABI offset mismatch");

std::int32_t peanuts_guest_memory_budget_plan(
    std::uint64_t total_memory_bytes,
    std::uint64_t available_memory_bytes,
    std::uint64_t memory_threshold_bytes,
    std::uint32_t low_memory,
    std::uint32_t low_ram_device,
    PeanutsGuestMemoryBudgetReport* output) noexcept;

std::int32_t peanuts_title_session_create_from_pfs0_owned_fd_with_memory_sample(
    std::int32_t owned_fd,
    const std::uint8_t* prod_keys,
    std::size_t prod_keys_size,
    const std::uint8_t* title_keys,
    std::size_t title_keys_size,
    std::uint64_t total_memory_bytes,
    std::uint64_t available_memory_bytes,
    std::uint64_t memory_threshold_bytes,
    std::uint32_t low_memory,
    std::uint32_t low_ram_device,
    PeanutsTitleSessionCreateReport* output,
    PeanutsGuestMemoryBudgetReport* plan_output) noexcept;

std::int32_t peanuts_title_session_create_from_pfs0_owned_fd(
    std::int32_t owned_fd,
    const std::uint8_t* prod_keys,
    std::size_t prod_keys_size,
    const std::uint8_t* title_keys,
    std::size_t title_keys_size,
    std::uint64_t guest_memory_budget_bytes,
    PeanutsTitleSessionCreateReport* output) noexcept;
std::int32_t peanuts_title_session_create_from_xci_owned_fd_with_memory_sample(
    std::int32_t owned_fd,
    const std::uint8_t* prod_keys,
    std::size_t prod_keys_size,
    const std::uint8_t* title_keys,
    std::size_t title_keys_size,
    std::uint64_t total_memory_bytes,
    std::uint64_t available_memory_bytes,
    std::uint64_t memory_threshold_bytes,
    std::uint32_t low_memory,
    std::uint32_t low_ram_device,
    PeanutsTitleSessionCreateReport* output,
    PeanutsGuestMemoryBudgetReport* plan_output) noexcept;
std::int32_t peanuts_title_session_create_from_xci_owned_fd(
    std::int32_t owned_fd,
    const std::uint8_t* prod_keys,
    std::size_t prod_keys_size,
    const std::uint8_t* title_keys,
    std::size_t title_keys_size,
    std::uint64_t guest_memory_budget_bytes,
    PeanutsTitleSessionCreateReport* output) noexcept;
std::int32_t peanuts_title_session_mount_bktr_update_from_pfs0_owned_fds(
    std::uint64_t session_handle,
    std::int32_t owned_base_fd,
    std::int32_t owned_update_fd,
    const std::uint8_t* prod_keys,
    std::size_t prod_keys_size,
    const std::uint8_t* title_keys,
    std::size_t title_keys_size,
    std::uint32_t program_id_offset) noexcept;
std::int32_t peanuts_title_session_mount_bktr_update_from_xci_owned_fds(
    std::uint64_t session_handle,
    std::int32_t owned_base_fd,
    std::int32_t owned_update_fd,
    const std::uint8_t* prod_keys,
    std::size_t prod_keys_size,
    const std::uint8_t* title_keys,
    std::size_t title_keys_size,
    std::uint32_t program_id_offset) noexcept;

std::int32_t peanuts_title_session_attach_dlc_from_pfs0_owned_fd(
    std::uint64_t session_handle,
    std::int32_t owned_dlc_fd,
    const std::uint8_t* prod_keys,
    std::size_t prod_keys_size,
    const std::uint8_t* title_keys,
    std::size_t title_keys_size) noexcept;
std::int32_t peanuts_title_session_attach_layeredfs_mod_directory(
    std::uint64_t session_handle,
    const std::uint8_t* path_bytes,
    std::size_t path_len) noexcept;

std::int32_t peanuts_title_session_set_cheat_program(
    std::uint64_t session_handle,
    const std::uint32_t* program_words,
    std::size_t program_word_count,
    std::uint32_t enabled) noexcept;
std::int32_t peanuts_title_session_set_cheat_paused(
    std::uint64_t session_handle,
    std::uint32_t paused) noexcept;
std::int32_t peanuts_title_session_register_cheat_memory_region(
    std::uint64_t session_handle,
    std::uint32_t memory_type,
    std::uint64_t base,
    std::uint64_t size) noexcept;
std::int32_t peanuts_title_session_run_slice(
    std::uint64_t session_handle,
    std::uint64_t instruction_budget,
    PeanutsTitleSessionStepReport* output) noexcept;
std::int32_t peanuts_title_session_query(
    std::uint64_t session_handle,
    PeanutsTitleSessionStepReport* output) noexcept;
// Permission-checked, revisioned readback from the title's process-owned memory.
std::int32_t peanuts_title_session_read_guest_memory(
    std::uint64_t session_handle,
    std::uint64_t guest_address,
    std::uint8_t* output,
    std::size_t output_size,
    std::uint64_t* output_revision) noexcept;
std::int32_t peanuts_title_session_guest_memory_revision(
    std::uint64_t session_handle,
    std::uint64_t guest_address,
    std::size_t length,
    std::uint64_t* output_revision) noexcept;

// Per-process Tegra GPU VA metadata mapped onto that title's CPU GuestMemory.
// This software mapping layer does not construct Tegra hardware PTEs.
std::int32_t peanuts_title_session_add_gpu_va_region(
    std::uint64_t session_handle,
    std::uint64_t base,
    std::uint32_t page_size,
    std::uint64_t page_count) noexcept;
std::int32_t peanuts_title_session_reserve_gpu_va(
    std::uint64_t session_handle,
    std::uint64_t pages,
    std::uint32_t page_size,
    std::uint64_t alignment,
    std::uint64_t* output_gpu_va) noexcept;
std::int32_t peanuts_title_session_free_gpu_va(
    std::uint64_t session_handle,
    std::uint64_t gpu_va,
    std::uint64_t pages,
    std::uint32_t page_size) noexcept;
std::int32_t peanuts_title_session_register_gpu_memory(
    std::uint64_t session_handle,
    std::uint32_t memory_handle,
    std::uint64_t guest_cpu_base,
    std::uint64_t byte_len,
    std::uint8_t access,
    PeanutsTitleGpuMemoryObjectIdentity* output_identity) noexcept;
std::int32_t peanuts_title_session_map_gpu_buffer(
    std::uint64_t session_handle,
    std::uint32_t memory_handle,
    std::uint64_t generation,
    std::uint64_t buffer_offset,
    std::uint64_t mapping_size,
    std::uint64_t gpu_va) noexcept;
std::int32_t peanuts_title_session_unmap_gpu_buffer(
    std::uint64_t session_handle,
    std::uint64_t gpu_va) noexcept;
std::int32_t peanuts_title_session_unregister_gpu_memory(
    std::uint64_t session_handle,
    std::uint32_t memory_handle,
    std::uint64_t generation) noexcept;
std::int32_t peanuts_title_session_read_guest_gpu_memory(
    std::uint64_t session_handle,
    std::uint64_t guest_gpu_va,
    std::uint8_t* output,
    std::size_t output_size,
    std::uint64_t* output_revision) noexcept;
std::int32_t peanuts_title_session_guest_gpu_memory_revision(
    std::uint64_t session_handle,
    std::uint64_t guest_gpu_va,
    std::size_t length,
    std::uint64_t* output_revision) noexcept;
std::int32_t peanuts_title_session_guest_gpu_buffer_identity(
    std::uint64_t session_handle,
    std::uint64_t guest_gpu_va,
    std::size_t length,
    PeanutsTitleGuestGpuBufferIdentity* output_identity) noexcept;
std::int32_t peanuts_title_session_read_guest_gpu_memory_with_identity(
    std::uint64_t session_handle,
    std::uint64_t guest_gpu_va,
    std::uint32_t expected_memory_handle,
    std::uint64_t expected_allocation_generation,
    std::uint64_t expected_allocation_offset,
    std::uint8_t* output,
    std::size_t output_size,
    std::uint64_t* output_revision) noexcept;

// Process-owned Switch NvMap/nvhost-as-gpu/nvhost-gpu ioctl backend.
// device_kind: 0=/dev/nvmap, 1=/dev/nvhost-as-gpu, 2=/dev/nvhost-gpu.
// Legacy ioctl payloads are <=64 B; Ioctl2 currently accepts the 24-byte
// SUBMIT_GPFIFO2 header plus a separate inline entry buffer <=8192 B.
std::int32_t peanuts_title_session_nvdrv_open(
    std::uint64_t session_handle,
    std::uint32_t device_kind,
    std::uint32_t* output_fd) noexcept;
std::int32_t peanuts_title_session_nvdrv_ioctl(
    std::uint64_t session_handle,
    std::uint32_t fd,
    std::uint32_t command,
    const std::uint8_t* input,
    std::size_t input_length,
    std::uint8_t* output,
    std::size_t output_capacity,
    std::size_t* output_length,
    std::uint32_t* output_nv_result) noexcept;
std::int32_t peanuts_title_session_nvdrv_ioctl2(
    std::uint64_t session_handle,
    std::uint32_t fd,
    std::uint32_t command,
    const std::uint8_t* input,
    std::size_t input_length,
    const std::uint8_t* inline_input,
    std::size_t inline_input_length,
    std::uint8_t* output,
    std::size_t output_capacity,
    std::size_t* output_length,
    std::uint32_t* output_nv_result) noexcept;
std::int32_t peanuts_title_session_nvdrv_close(
    std::uint64_t session_handle,
    std::uint32_t fd) noexcept;

// Per-title Android input ingress. The Rust state is not yet the guest HID ABI.
std::int32_t peanuts_title_session_hid_update_key(
    std::uint64_t session_handle, std::int32_t device_id,
    std::int32_t android_key_code, std::uint32_t pressed,
    std::uint32_t* output_mapped) noexcept;
std::int32_t peanuts_title_session_hid_update_axes(
    std::uint64_t session_handle, std::int32_t device_id,
    float left_x, float left_y, float right_x, float right_y,
    float left_trigger, float right_trigger) noexcept;
std::int32_t peanuts_title_session_hid_update_touch(
    std::uint64_t session_handle, std::uint32_t pointer_id,
    float x, float y, std::uint32_t width, std::uint32_t height,
    std::uint32_t active) noexcept;
std::int32_t peanuts_title_session_hid_remove_device(
    std::uint64_t session_handle, std::int32_t device_id) noexcept;
std::int32_t peanuts_title_session_hid_clear_touches(
    std::uint64_t session_handle) noexcept;

std::int32_t peanuts_title_session_trim_cached_guest_memory(
    std::uint64_t session_handle,
    std::uint64_t* output_released_bytes) noexcept;
std::int32_t peanuts_title_session_recompress_idle_guest_memory_zstd(
    std::uint64_t session_handle,
    std::uint32_t maximum_pages,
    PeanutsTitleSessionZstdRecompressionReport* output) noexcept;
std::int32_t peanuts_title_session_apply_memory_pressure(
    std::uint64_t session_handle,
    std::uint64_t total_memory_bytes,
    std::uint64_t available_memory_bytes,
    std::uint64_t memory_threshold_bytes,
    std::uint32_t low_memory,
    std::uint32_t low_ram_device,
    PeanutsTitleSessionMemoryPressureReport* output) noexcept;

std::int32_t peanuts_title_session_stop_and_release(
    std::uint64_t session_handle) noexcept;
std::size_t peanuts_title_session_last_error(
    std::uint8_t* output,
    std::size_t output_capacity) noexcept;

// Rust-owned validation for selected package and prod.keys inputs.
std::int32_t peanuts_diagnostic_detect_package_format(
    std::uint64_t file_size,
    const std::uint8_t* package_prefix,
    std::size_t package_prefix_size,
    const std::uint8_t* xci_card_header_magic,
    std::size_t xci_magic_size) noexcept;
std::int32_t peanuts_nca_prod_keys_validate_size(std::uint64_t size) noexcept;
std::uint64_t peanuts_nca_prod_keys_maximum_bytes() noexcept;
std::int32_t peanuts_nca_header_key_parse_prod_keys(
    const std::uint8_t* contents,
    std::size_t size,
    std::uint8_t* output,
    std::size_t output_capacity) noexcept;
std::int32_t peanuts_nca_key_area_key_parse_prod_keys(
    const std::uint8_t* contents,
    std::size_t size,
    std::uint8_t key_index,
    std::uint8_t generation,
    std::uint8_t* output,
    std::size_t output_capacity) noexcept;
void peanuts_nca_secure_clear_key(
    std::uint8_t* output,
    std::size_t capacity) noexcept;

// Rust-owned static ELF64/AArch64 PT_LOAD validation and mapping plan.
// C++ remains the adapter that materializes these descriptors into its
// currently-owned MappedGuestAddressSpace.
enum PeanutsStaticElfPlanStatus : std::int32_t {
    PEANUTS_STATIC_ELF_PLAN_OK = 0,
    PEANUTS_STATIC_ELF_PLAN_INVALID_ARGUMENT = -1,
    PEANUTS_STATIC_ELF_PLAN_INVALID_IMAGE = -2,
    PEANUTS_STATIC_ELF_PLAN_SEGMENT_CAPACITY_TOO_SMALL = -3,
    PEANUTS_STATIC_ELF_PLAN_CAPACITY_EXCEEDED = -4,
    PEANUTS_STATIC_ELF_PLAN_INVALID_IMAGE_SIZE = -5,
    PEANUTS_STATIC_ELF_PLAN_INVALID_IDENTIFICATION = -6,
    PEANUTS_STATIC_ELF_PLAN_UNSUPPORTED_HEADER = -7,
    PEANUTS_STATIC_ELF_PLAN_INVALID_PROGRAM_HEADER_COUNT = -8,
    PEANUTS_STATIC_ELF_PLAN_PROGRAM_HEADER_TABLE_OUT_OF_BOUNDS = -9,
    PEANUTS_STATIC_ELF_PLAN_UNSUPPORTED_SEGMENT_TYPE = -10,
    PEANUTS_STATIC_ELF_PLAN_INVALID_SEGMENT_FLAGS_OR_SIZE = -11,
    PEANUTS_STATIC_ELF_PLAN_SEGMENT_RANGE_OR_ALIGNMENT_INVALID = -12,
    PEANUTS_STATIC_ELF_PLAN_PAGE_RANGE_OVERFLOW = -13,
    PEANUTS_STATIC_ELF_PLAN_IMAGE_MEMORY_BUDGET_EXCEEDED = -14,
    PEANUTS_STATIC_ELF_PLAN_OVERLAPPING_SEGMENTS = -15,
    PEANUTS_STATIC_ELF_PLAN_INVALID_ENTRY_POINT = -16,
    PEANUTS_STATIC_ELF_PLAN_STACK_OVERLAP = -17,
    PEANUTS_STATIC_ELF_PLAN_PROCESS_MEMORY_BUDGET_EXCEEDED = -18,
    PEANUTS_STATIC_ELF_PLAN_INTERNAL_MEMORY_ERROR = -19
};
struct PeanutsStaticElfLoadPlan {
    std::uint32_t abiVersion;
    std::uint32_t segmentCount;
    std::uint64_t entryPoint;
    std::uint64_t stackBase;
    std::uint64_t stackSize;
    std::uint64_t stackPointer;
    std::uint64_t mappedImageBytes;
};
struct PeanutsStaticElfLoadSegment {
    std::uint64_t pageBase;
    std::uint64_t pageEnd;
    std::uint64_t virtualAddress;
    std::uint64_t memorySize;
    std::uint64_t fileOffset;
    std::uint64_t fileSize;
    std::uint32_t flags;
    std::uint32_t reserved;
};
struct PeanutsRustGuestElfRunReport {
    std::uint32_t abiVersion;
    std::int32_t status;
    std::uint32_t exitKind;
    std::uint32_t svcImmediate;
    std::uint32_t segmentCount;
    std::uint32_t cyclesRequested;
    std::uint32_t cyclesCompleted;
    std::uint32_t errorCode;
    std::uint64_t entryPoint;
    std::uint64_t stackPointer;
    std::uint64_t mappedImageBytes;
    std::uint64_t firstGuestResultX0;
    std::uint64_t lastGuestResultX0;
    std::uint64_t guestPc;
    std::uint64_t executedInstructions;
};
struct PeanutsRustGuestProcessRuntimeReport {
    std::uint32_t abiVersion;
    std::int32_t status;
    std::int32_t firstSliceDisposition;
    std::int32_t secondSliceDisposition;
    std::int32_t processState;
    std::uint32_t reserved;
    std::uint64_t processId;
    std::uint64_t addressSpaceGeneration;
    std::uint64_t entryPoint;
    std::uint64_t stackPointer;
    std::uint64_t resultX0;
    std::uint64_t persistedData;
    std::uint32_t memoryRegionCount;
    std::uint32_t addressSpaceDestroyed;
};
static_assert(sizeof(PeanutsRustGuestProcessRuntimeReport) == 80,
              "Rust guest process report ABI layout mismatch");
std::int32_t peanuts_rust_guest_process_runtime_smoke(
    PeanutsRustGuestProcessRuntimeReport* output) noexcept;

std::int32_t peanuts_rust_guest_elf_run(
    const std::uint8_t* image,
    std::size_t image_size,
    std::uint64_t memory_budget_bytes,
    std::uint64_t instruction_budget,
    std::uint32_t cycles,
    PeanutsRustGuestElfRunReport* output) noexcept;

std::int32_t peanuts_elf64_aarch64_plan(
    const std::uint8_t* image,
    std::size_t image_size,
    std::uint64_t process_memory_budget,
    PeanutsStaticElfLoadPlan* summary,
    PeanutsStaticElfLoadSegment* segments,
    std::size_t segment_capacity) noexcept;

// Maxwell FIFO_DMA packet decoder. Packet translation is distinct from guest
// shader ISA decoding; the caller owns both buffers during this synchronous call.
struct PeanutsMaxwellMethodWrite {
    std::uint8_t subchannel;
    std::uint16_t method;
    std::uint32_t value;
};

enum PeanutsMaxwellDecodeStatus : std::int32_t {
    PEANUTS_MAXWELL_DECODE_OK = 0,
    PEANUTS_MAXWELL_DECODE_NULL_INPUT = -1,
    PEANUTS_MAXWELL_DECODE_INPUT_LIMIT_EXCEEDED = -2,
    PEANUTS_MAXWELL_DECODE_WRITE_LIMIT_EXCEEDED = -3,
    PEANUTS_MAXWELL_DECODE_ZERO_PAYLOAD_COUNT = -4,
    PEANUTS_MAXWELL_DECODE_UNSUPPORTED_HEADER_OPCODE = -5,
    PEANUTS_MAXWELL_DECODE_TRUNCATED_PAYLOAD = -6,
    PEANUTS_MAXWELL_DECODE_METHOD_ADDRESS_OVERFLOW = -7,
    PEANUTS_MAXWELL_DECODE_OUTPUT_BUFFER_TOO_SMALL = -8,
    PEANUTS_MAXWELL_DECODE_INVALID_OUTPUT = -9
};

enum class PeanutsMaxwellIndexElementSize : std::uint8_t { UInt8=0, UInt16=1, UInt32=2 };
struct PeanutsMaxwellIndexBufferState {
    std::uint64_t address, limitAddress;
    PeanutsMaxwellIndexElementSize elementSize;
    bool addressValid, limitValid, sizeValid, addressUpperValid, addressLowerValid, limitUpperValid, limitLowerValid;
};
struct PeanutsMaxwellVertexStreamState {
    std::uint64_t address, limitAddress;
    std::uint32_t stride, divisor;
    bool enabled, formatValid, addressValid, limitValid, divisorValid, perInstance, perInstanceValid;
    bool addressUpperValid, addressLowerValid, limitUpperValid, limitLowerValid;
};
struct PeanutsMaxwellVertexAttributeState {
    std::uint8_t bufferId, componentFormat, numericType;
    std::uint16_t offset;
    bool active, swapRedBlue, valid;
};
struct PeanutsMaxwellBSubchannelState {
    std::uint16_t objectClass;
    PeanutsMaxwellIndexBufferState index;
    PeanutsMaxwellVertexStreamState vertexArrays[16];
    PeanutsMaxwellVertexAttributeState attributes[32];
    std::uint32_t drawArraysFirst, drawElementsFirst, vertexBeginValue;
    bool drawArraysFirstValid, drawElementsFirstValid, vertexBeginValid;
};
struct PeanutsMaxwellBStateCore { PeanutsMaxwellBSubchannelState subchannels[8]; };
enum PeanutsMaxwellBStateApplyStatus : std::int32_t {
    PEANUTS_MAXWELL_B_STATE_UNHANDLED = 0,
    PEANUTS_MAXWELL_B_STATE_RECOGNIZED = 1,
    PEANUTS_MAXWELL_B_STATE_CLASS_BINDING = 2,
    PEANUTS_MAXWELL_B_STATE_INVALID_POINTER = -1,
    PEANUTS_MAXWELL_B_STATE_INVALID_METHOD_WRITE = -2,
    PEANUTS_MAXWELL_B_STATE_INVALID_INDEX_ELEMENT_SIZE = -3,
    PEANUTS_MAXWELL_B_STATE_INVALID_VERTEX_BEGIN_PRIMITIVE = -4
};

std::int32_t peanuts_maxwell_b_state_apply_register_write(
    PeanutsMaxwellBStateCore* state, std::uint8_t subchannel,
    std::uint16_t method, std::uint32_t value) noexcept;
std::int32_t peanuts_maxwell_b_state_clear(PeanutsMaxwellBStateCore* state) noexcept;

std::uint32_t peanuts_maxwell_map_topology(std::uint8_t raw) noexcept;
std::uint8_t peanuts_maxwell_component_byte_width(std::uint8_t raw) noexcept;
std::uint8_t peanuts_maxwell_map_vertex_format(
    std::uint8_t raw_format, std::uint8_t numeric_type,
    std::uint8_t swap_red_blue) noexcept;

enum PeanutsMaxwellDrawValidationStatus : std::int32_t {
    PEANUTS_MAXWELL_DRAW_VALIDATION_OK = 0,
    PEANUTS_MAXWELL_DRAW_VALIDATION_INVALID_POINTER = -1,
    PEANUTS_MAXWELL_DRAW_VALIDATION_ZERO_ARRAY_COUNT = 1,
    PEANUTS_MAXWELL_DRAW_VALIDATION_ZERO_INDEXED_COUNT = 2,
    PEANUTS_MAXWELL_DRAW_VALIDATION_MISSING_VERTEX_BEGIN = 3,
    PEANUTS_MAXWELL_DRAW_VALIDATION_MISSING_ARRAY_FIRST = 4,
    PEANUTS_MAXWELL_DRAW_VALIDATION_MISSING_ELEMENTS_FIRST = 5,
    PEANUTS_MAXWELL_DRAW_VALIDATION_INCOMPLETE_INDEX_BUFFER = 6,
    PEANUTS_MAXWELL_DRAW_VALIDATION_INVALID_INDEX_ELEMENT_SIZE = 7,
    PEANUTS_MAXWELL_DRAW_VALIDATION_INDEX_ARITHMETIC_OVERFLOW = 8,
    PEANUTS_MAXWELL_DRAW_VALIDATION_INDEX_EXCEEDS_CONSERVATIVE_LIMIT = 9,
    PEANUTS_MAXWELL_DRAW_VALIDATION_DRAW_EVENT_LIMIT_EXCEEDED = 10
};
struct PeanutsMaxwellDrawValidationInput {
    std::uint8_t indexed, first_valid, vertex_begin_valid;
    std::uint8_t index_address_valid, index_limit_valid, index_size_valid;
    std::uint8_t index_element_size, reserved;
    std::uint32_t first, count, vertex_begin_value, draw_count, max_draw_count;
    std::uint64_t index_address, index_limit_address;
};
struct PeanutsMaxwellDrawValidationResult {
    std::uint32_t topology, instance_subsequent, index_element_bytes, reserved;
    std::uint64_t index_start_address, index_end_address;
};
std::int32_t peanuts_maxwell_b_validate_draw(
    const PeanutsMaxwellDrawValidationInput* input,
    PeanutsMaxwellDrawValidationResult* output) noexcept;

enum PeanutsMaxwellRenderStateStatus : std::int32_t {
    PEANUTS_MAXWELL_RENDER_STATE_OK = 0,
    PEANUTS_MAXWELL_RENDER_STATE_INVALID_POINTER = -1,
    PEANUTS_MAXWELL_RENDER_STATE_INVALID_METHOD_WRITE = -2,
    PEANUTS_MAXWELL_RENDER_STATE_WRITE_COUNT_OVERFLOW = -3,
    PEANUTS_MAXWELL_RENDER_STATE_WRITE_LIMIT_EXCEEDED = -4
};

struct PeanutsMaxwellRawMethodValue {
    std::uint32_t raw;
    std::uint32_t valid;
};
struct PeanutsMaxwellRawColorTargetState {
    PeanutsMaxwellRawMethodValue addressUpper, addressLower, width, height;
    PeanutsMaxwellRawMethodValue format, memoryLayout, thirdDimension, arrayPitch, layerOffset;
};
struct PeanutsMaxwellRawViewportTransformState {
    PeanutsMaxwellRawMethodValue scaleX, scaleY, scaleZ, offsetX, offsetY, offsetZ;
    PeanutsMaxwellRawMethodValue coordinateSwizzle, snapGridPrecision;
};
struct PeanutsMaxwellRawViewportClipState {
    PeanutsMaxwellRawMethodValue horizontal, vertical, minZ, maxZ;
};
struct PeanutsMaxwellRawWindowClipState {
    PeanutsMaxwellRawMethodValue horizontal, vertical;
};
struct PeanutsMaxwellRawScissorState {
    PeanutsMaxwellRawMethodValue enable, horizontal, vertical;
};

struct PeanutsMaxwellRenderStateSnapshot {
    std::uint16_t objectClass;
    std::uint16_t reserved;
    PeanutsMaxwellRawColorTargetState colorTargets[8];
    PeanutsMaxwellRawViewportTransformState viewportTransforms[16];
    PeanutsMaxwellRawViewportClipState viewportClips[16];
    PeanutsMaxwellRawWindowClipState windowClips[8];
    PeanutsMaxwellRawScissorState scissors[16];
    PeanutsMaxwellRawMethodValue viewportZClip, viewportPixel;
    PeanutsMaxwellRawMethodValue viewportScaleOffset, viewportClipControl;
};

struct PeanutsMaxwellRenderStateCaptureState {
    PeanutsMaxwellRenderStateSnapshot subchannels[8];
    std::uint64_t writeCount;
};

struct PeanutsMaxwellRenderStateCaptureReport {
    std::uint32_t ok;
    std::uint32_t reserved;
    std::uint64_t writes;
    std::uint64_t classBindings;
    std::uint64_t recognizedRenderWrites;
};

std::int32_t peanuts_maxwell_render_state_apply_write(
    PeanutsMaxwellRenderStateCaptureState* state,
    const PeanutsMaxwellMethodWrite* write,
    PeanutsMaxwellRenderStateCaptureReport* output) noexcept;
std::int32_t peanuts_maxwell_render_state_apply_batch(
    PeanutsMaxwellRenderStateCaptureState* state,
    const PeanutsMaxwellMethodWrite* writes,
    std::size_t write_count,
    std::size_t max_writes,
    PeanutsMaxwellRenderStateCaptureReport* output) noexcept;
std::int32_t peanuts_maxwell_render_state_clear(
    PeanutsMaxwellRenderStateCaptureState* state) noexcept;

std::int32_t peanuts_maxwell_decode_pushbuffer(
    const std::uint32_t* words,
    std::size_t word_count,
    std::size_t max_writes,
    PeanutsMaxwellMethodWrite* output,
    std::size_t output_capacity,
    std::size_t* out_write_count,
    std::size_t* out_packet_count) noexcept;

// Low 32 bits: action (0..4); high 32 bits: reason (1..10).
std::uint64_t peanuts_runtime_policy_evaluate_governor(
    double guest_frame_budget_ms,
    double frame_interval_p95_ms,
    double cpu_submit_p95_ms,
    double gpu_execution_p95_ms,
    std::int32_t thermal_status,
    double available_memory_fraction,
    std::uint32_t dynamic_resolution_supported,
    std::uint32_t low_memory) noexcept;

struct PeanutsGuestMemoryBudgetFfi {
    std::uint32_t sample_valid;
    std::uint64_t total_bytes;
    std::uint64_t available_bytes;
    std::uint64_t host_reserve_bytes;
    std::uint64_t recommended_maximum_guest_resident_bytes;
    std::uint32_t low_memory;
};

std::int32_t peanuts_runtime_policy_guest_memory_budget(
    std::uint64_t total_bytes,
    std::uint64_t available_bytes,
    std::uint64_t threshold_bytes,
    std::uint32_t low_memory,
    PeanutsGuestMemoryBudgetFfi* output) noexcept;

// Versioned flat frame-batch ABI. C++ owns the storage and keeps it alive only
// for this call; Rust validates it synchronously and retains no pointer.
struct PeanutsGraphicsBatchHeader {
    std::uint32_t abi_version;
    std::uint32_t header_bytes;
    std::uint32_t total_bytes;
    std::uint32_t packet_count;
    std::uint64_t frame_sequence;
};

struct PeanutsGraphicsCommandPacket {
    std::uint32_t opcode;
    std::uint32_t flags;
    std::uint32_t payload_offset;
    std::uint32_t payload_bytes;
};

struct PeanutsGraphicsBatchValidation {
    std::uint32_t valid;
    std::uint32_t abi_version;
    std::uint32_t packet_count;
    std::uint32_t total_bytes;
    std::uint64_t frame_sequence;
};

// Version-1 opaque payload schema for one already-validated Maxwell draw.
// Addresses are guest GPU virtual addresses, never Vulkan handles.
struct PeanutsGraphicsDrawPayloadHeader {
    std::uint32_t payload_version;
    std::uint32_t subchannel;
    std::uint32_t topology;
    std::uint32_t raw_maxwell_topology;
    std::uint32_t draw_flags; // bit 0: indexed
    std::uint32_t first_vertex_or_index;
    std::uint32_t element_count;
    std::uint32_t index_element_bytes;
    std::uint32_t binding_count;
    std::uint32_t attribute_count;
    std::uint64_t index_gpu_address;
    std::uint64_t index_required_bytes;
    std::uint64_t compatibility_key;
};

struct PeanutsGraphicsVertexBindingPayload {
    std::uint32_t buffer_id;
    std::uint32_t stride_bytes;
    std::uint32_t flags; // bit 0: per-instance
    std::uint32_t divisor;
    std::uint64_t guest_gpu_address;
    std::uint64_t required_bytes;
};

struct PeanutsGraphicsVertexAttributePayload {
    std::uint32_t attribute_index;
    std::uint32_t buffer_id;
    std::uint32_t offset_bytes;
    std::uint32_t backend_format;
    std::uint32_t raw_component_format;
    std::uint32_t raw_numeric_type;
    std::uint32_t byte_width;
    std::uint32_t flags; // bit 0: swap red/blue
};

std::int32_t peanuts_graphics_validate_command_batch(
    const std::uint8_t* data,
    std::size_t data_bytes,
    PeanutsGraphicsBatchValidation* output) noexcept;
std::int32_t peanuts_graphics_validate_submission_batch(
    const std::uint8_t* data,
    std::size_t data_bytes,
    PeanutsGraphicsBatchValidation* output) noexcept;
}

static_assert(sizeof(PeanutsStaticElfLoadPlan) == 48, "Rust static ELF plan ABI mismatch");
static_assert(sizeof(PeanutsStaticElfLoadSegment) == 56, "Rust static ELF segment ABI mismatch");
static_assert(sizeof(PeanutsGraphicsBatchHeader) == 24,
              "Rust graphics batch header ABI mismatch");
static_assert(sizeof(PeanutsGraphicsCommandPacket) == 16,
              "Rust graphics packet ABI mismatch");
static_assert(sizeof(PeanutsGraphicsBatchValidation) == 24,
              "Rust graphics batch validation ABI mismatch");
static_assert(sizeof(PeanutsGraphicsDrawPayloadHeader) == 64,
              "Rust graphics draw payload ABI mismatch");
static_assert(sizeof(PeanutsGraphicsVertexBindingPayload) == 32,
              "Rust graphics vertex binding payload ABI mismatch");
static_assert(sizeof(PeanutsGraphicsVertexAttributePayload) == 32,
              "Rust graphics vertex attribute payload ABI mismatch");

static_assert(sizeof(PeanutsRustGuestElfRunReport) == 88,
              "Rust guest ELF execution report ABI mismatch");

static_assert(sizeof(PeanutsMaxwellMethodWrite) == 8,
              "Rust Maxwell method-write ABI mismatch");
static_assert(offsetof(PeanutsMaxwellMethodWrite, subchannel) == 0,
              "Rust Maxwell subchannel offset mismatch");
static_assert(offsetof(PeanutsMaxwellMethodWrite, method) == 2,
              "Rust Maxwell method offset mismatch");
static_assert(offsetof(PeanutsMaxwellMethodWrite, value) == 4,
              "Rust Maxwell value offset mismatch");

static_assert(sizeof(PeanutsMaxwellIndexBufferState) == 24, "Rust Maxwell index-buffer ABI mismatch");
static_assert(sizeof(PeanutsMaxwellVertexStreamState) == 40, "Rust Maxwell vertex-stream ABI mismatch");
static_assert(sizeof(PeanutsMaxwellVertexAttributeState) == 10, "Rust Maxwell vertex-attribute ABI mismatch");
static_assert(sizeof(PeanutsMaxwellBSubchannelState) == 1008, "Rust Maxwell B197 subchannel ABI mismatch");
static_assert(offsetof(PeanutsMaxwellBSubchannelState, index) == 8, "Rust Maxwell B197 index offset mismatch");
static_assert(offsetof(PeanutsMaxwellBSubchannelState, vertexArrays) == 32, "Rust Maxwell B197 stream offset mismatch");
static_assert(offsetof(PeanutsMaxwellBSubchannelState, attributes) == 672, "Rust Maxwell B197 attribute offset mismatch");
static_assert(offsetof(PeanutsMaxwellBSubchannelState, drawArraysFirst) == 992, "Rust Maxwell B197 draw state offset mismatch");
static_assert(sizeof(PeanutsMaxwellBStateCore) == 8064, "Rust Maxwell B197 state-core ABI mismatch");

static_assert(sizeof(PeanutsMaxwellRawMethodValue) == 8,
              "Rust raw Maxwell method-value ABI mismatch");
static_assert(sizeof(PeanutsMaxwellRawColorTargetState) == 72,
              "Rust Maxwell color-target ABI mismatch");
static_assert(sizeof(PeanutsMaxwellRawViewportTransformState) == 64,
              "Rust Maxwell viewport-transform ABI mismatch");
static_assert(sizeof(PeanutsMaxwellRawViewportClipState) == 32,
              "Rust Maxwell viewport-clip ABI mismatch");
static_assert(sizeof(PeanutsMaxwellRawWindowClipState) == 16,
              "Rust Maxwell window-clip ABI mismatch");
static_assert(sizeof(PeanutsMaxwellRawScissorState) == 24,
              "Rust Maxwell scissor ABI mismatch");
static_assert(sizeof(PeanutsMaxwellRenderStateSnapshot) == 2660,
              "Rust Maxwell render snapshot ABI mismatch");
static_assert(offsetof(PeanutsMaxwellRenderStateSnapshot, colorTargets) == 4,
              "Rust Maxwell render snapshot offset mismatch");
static_assert(sizeof(PeanutsMaxwellRenderStateCaptureState) == 21288,
              "Rust Maxwell render capture state ABI mismatch");
static_assert(offsetof(PeanutsMaxwellRenderStateCaptureState, writeCount) == 21280,
              "Rust Maxwell render capture write-count offset mismatch");
static_assert(sizeof(PeanutsMaxwellRenderStateCaptureReport) == 32,
              "Rust Maxwell render capture report ABI mismatch");

static_assert(sizeof(PeanutsMaxwellDrawValidationInput) == 48,
              "Rust Maxwell draw-validation input ABI mismatch");
static_assert(offsetof(PeanutsMaxwellDrawValidationInput, first) == 8,
              "Rust Maxwell draw-validation input offset mismatch");
static_assert(offsetof(PeanutsMaxwellDrawValidationInput, index_address) == 32,
              "Rust Maxwell draw-validation address offset mismatch");
static_assert(sizeof(PeanutsMaxwellDrawValidationResult) == 32,
              "Rust Maxwell draw-validation result ABI mismatch");
static_assert(offsetof(PeanutsMaxwellDrawValidationResult, index_start_address) == 16,
              "Rust Maxwell draw-validation result offset mismatch");

struct PeanutsControlMetadataReportFfi {
    std::uint32_t abi_version;
    std::int32_t status;
    std::uint64_t title_id;
    std::uint32_t title_version;
    std::uint32_t language;
    std::uint32_t title_len;
    std::uint32_t publisher_len;
    std::uint32_t display_version_len;
    std::uint32_t icon_len;
};
static_assert(sizeof(PeanutsControlMetadataReportFfi) == 40,
              "Rust Control metadata report ABI layout mismatch");

extern "C" {
std::int32_t peanuts_control_metadata_extract_from_pfs0_owned_fd(
    std::int32_t owned_fd,
    const std::uint8_t* prod_keys,
    std::size_t prod_keys_len,
    const std::uint8_t* title_keys,
    std::size_t title_keys_len,
    std::uint64_t metadata_filesystem_index,
    const std::uint32_t* language_preferences,
    std::size_t language_preference_count,
    std::uint8_t* title_out,
    std::size_t title_capacity,
    std::uint8_t* publisher_out,
    std::size_t publisher_capacity,
    std::uint8_t* display_version_out,
    std::size_t display_version_capacity,
    std::uint8_t* icon_out,
    std::size_t icon_capacity,
    PeanutsControlMetadataReportFfi* report) noexcept;

std::int32_t peanuts_control_metadata_extract_from_xci_owned_fd(
    std::int32_t owned_fd,
    const std::uint8_t* prod_keys,
    std::size_t prod_keys_len,
    const std::uint8_t* title_keys,
    std::size_t title_keys_len,
    std::uint64_t metadata_filesystem_index,
    const std::uint32_t* language_preferences,
    std::size_t language_preference_count,
    std::uint8_t* title_out,
    std::size_t title_capacity,
    std::uint8_t* publisher_out,
    std::size_t publisher_capacity,
    std::uint8_t* display_version_out,
    std::size_t display_version_capacity,
    std::uint8_t* icon_out,
    std::size_t icon_capacity,
    PeanutsControlMetadataReportFfi* report) noexcept;

}

extern "C" std::uint64_t peanuts_title_session_active_handle() noexcept;
extern "C" std::int32_t peanuts_verify_title_readiness_pfs0_owned_fd(
    std::int32_t owned_fd,
    const std::uint8_t* prod_keys,
    std::size_t prod_keys_size,
    const std::uint8_t* title_keys,
    std::size_t title_keys_size,
    std::uint8_t* output,
    std::size_t output_capacity,
    std::size_t* out_len) noexcept;
extern "C" std::int32_t peanuts_verify_title_readiness_xci_owned_fd(
    std::int32_t owned_fd,
    const std::uint8_t* prod_keys,
    std::size_t prod_keys_size,
    const std::uint8_t* title_keys,
    std::size_t title_keys_size,
    std::uint8_t* output,
    std::size_t output_capacity,
    std::size_t* out_len) noexcept;

extern "C" std::int32_t peanuts_inspect_verified_cnmt_pfs0_owned_fd(
    std::int32_t owned_fd,
    const std::uint8_t* prod_keys,
    std::size_t prod_keys_size,
    const std::uint8_t* title_keys,
    std::size_t title_keys_size,
    std::uint8_t* output,
    std::size_t output_capacity,
    std::size_t* out_len) noexcept;
extern "C" std::int32_t peanuts_inspect_verified_cnmt_xci_owned_fd(
    std::int32_t owned_fd,
    const std::uint8_t* prod_keys,
    std::size_t prod_keys_size,
    const std::uint8_t* title_keys,
    std::size_t title_keys_size,
    std::uint8_t* output,
    std::size_t output_capacity,
    std::size_t* out_len) noexcept;
