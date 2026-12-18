#pragma once

#include <cstdint>

// Stable C ABI boundary between the existing C++ Android runtime and Rust.
// Keep signatures/layouts in sync with rust/peanuts-graphics-core/src.
extern "C" {
std::uint32_t peanuts_rust_core_abi_version() noexcept;
std::int32_t peanuts_rust_core_self_check() noexcept;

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
}
