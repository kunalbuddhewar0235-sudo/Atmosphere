#pragma once

#include <cstddef>
#include <cstdint>

// Stable C ABI boundary between the existing C++ Android runtime and Rust.
// Keep signatures/layouts in sync with rust/peanuts-graphics-core/src.
extern "C" {
std::uint32_t peanuts_rust_core_abi_version() noexcept;
std::int32_t peanuts_rust_core_self_check() noexcept;

struct PeanutsPfs0EntryFfi {
    std::uint64_t file_offset;
    std::uint64_t file_size;
    std::uint32_t name_offset;
    std::uint32_t name_length;
};
struct PeanutsPfs0ResultFfi {
    std::int32_t error;
    std::uint32_t entry_index;
    std::uint32_t entry_count;
    std::uint32_t reserved;
};
std::int32_t peanuts_pfs0_validate_metadata(
    const std::uint8_t* header, std::size_t header_size,
    const std::uint8_t* raw_entries, std::size_t raw_entries_size,
    const std::uint8_t* string_table, std::size_t string_table_size,
    std::uint64_t data_region_size,
    PeanutsPfs0EntryFfi* output, std::size_t output_capacity,
    PeanutsPfs0ResultFfi* result) noexcept;

struct PeanutsHfs0EntryFfi {
    std::uint64_t file_offset;
    std::uint64_t file_size;
    std::uint32_t name_offset;
    std::uint32_t name_length;
    std::uint32_t hashed_size;
    std::uint32_t reserved;
    std::uint8_t hash[32];
};
struct PeanutsHfs0ResultFfi {
    std::int32_t error;
    std::uint32_t entry_index;
    std::uint32_t entry_count;
    std::uint32_t reserved;
};
std::int32_t peanuts_hfs0_validate_metadata(
    const std::uint8_t* header, std::size_t header_size,
    const std::uint8_t* raw_entries, std::size_t raw_entries_size,
    const std::uint8_t* string_table, std::size_t string_table_size,
    std::uint64_t data_region_size,
    PeanutsHfs0EntryFfi* output, std::size_t output_capacity,
    PeanutsHfs0ResultFfi* result) noexcept;

struct PeanutsXciHeaderResultFfi {
    std::int32_t error;
    std::uint32_t reserved;
    std::uint64_t root_hfs0_offset;
    std::uint64_t root_header_size;
};
std::int32_t peanuts_xci_validate_card_header(
    const std::uint8_t* header, std::size_t header_size,
    std::uint64_t source_size,
    PeanutsXciHeaderResultFfi* result) noexcept;
std::int32_t peanuts_xci_validate_root_partition_name(
    const std::uint8_t* name, std::size_t name_size) noexcept;
std::int32_t peanuts_xci_validate_root_partition_count(
    std::uint32_t count) noexcept;

struct PeanutsElfLoadSegmentFfi {
    std::uint64_t page_base;
    std::uint64_t page_end;
    std::uint64_t virtual_address;
    std::uint64_t memory_size;
    std::uint64_t file_offset;
    std::uint64_t file_size;
    std::uint32_t flags;
    std::uint32_t reserved;
};
struct PeanutsElfLoadPlanFfi {
    std::int32_t error;
    std::uint32_t segment_index;
    std::uint64_t entry_point;
    std::uint64_t mapped_image_bytes;
    std::uint32_t segment_count;
    std::uint32_t reserved;
    std::uint64_t stack_base;
    std::uint64_t stack_size;
};
std::int32_t peanuts_elf64_aarch64_build_load_plan(
    const std::uint8_t* image, std::size_t image_size,
    std::uint64_t process_memory_budget,
    PeanutsElfLoadSegmentFfi* segments, std::size_t segment_capacity,
    PeanutsElfLoadPlanFfi* result) noexcept;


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
}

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

static_assert(sizeof(PeanutsPfs0EntryFfi) == 24, "Rust PFS0 entry ABI mismatch");
static_assert(sizeof(PeanutsPfs0ResultFfi) == 16, "Rust PFS0 result ABI mismatch");
static_assert(sizeof(PeanutsHfs0EntryFfi) == 64, "Rust HFS0 entry ABI mismatch");
static_assert(sizeof(PeanutsHfs0ResultFfi) == 16, "Rust HFS0 result ABI mismatch");
static_assert(sizeof(PeanutsXciHeaderResultFfi) == 24, "Rust XCI header ABI mismatch");
static_assert(sizeof(PeanutsElfLoadSegmentFfi) == 56, "Rust ELF segment ABI mismatch");
static_assert(sizeof(PeanutsElfLoadPlanFfi) == 48, "Rust ELF plan ABI mismatch");
