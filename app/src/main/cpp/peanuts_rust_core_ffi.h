#pragma once

#include <cstdint>

// Stable C ABI boundary between the existing C++ Android runtime and Rust.
// Keep these signatures in sync with rust/peanuts-graphics-core/src/lib.rs.
extern "C" {
std::uint32_t peanuts_rust_core_abi_version() noexcept;
std::int32_t peanuts_rust_core_self_check() noexcept;
}
