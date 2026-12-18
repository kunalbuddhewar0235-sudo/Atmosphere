#pragma once

#include <cstddef>
#include <cstdint>

// Stable C ABI for the Rust-owned CNMT structural parser.
// Pointers are borrowed only for the duration of the call. Output arrays are
// caller-owned and must not overlap the input or other output objects.
extern "C" {
struct PeanutsCnmtSummaryFfi {
    std::uint64_t title_id;
    std::uint32_t version;
    std::uint8_t content_meta_type;
    std::uint8_t platform;
    std::uint16_t extended_header_size;
    std::uint8_t attributes;
    std::uint8_t reserved[3];
    std::uint32_t required_download_system_version;
    std::size_t content_count;
    std::size_t content_meta_count;
    std::size_t opaque_extended_data_bytes;
    std::uint8_t trailing_digest_present;
    std::uint8_t trailing_digest_verified;
};

struct PeanutsCnmtContentRecordFfi {
    std::uint8_t hash[32];
    std::uint8_t content_id[16];
    std::uint64_t size;
    std::uint8_t attributes;
    std::uint8_t content_type;
    std::uint8_t id_offset;
    std::uint8_t reserved[5];
};

struct PeanutsCnmtContentMetaRecordFfi {
    std::uint64_t id;
    std::uint32_t version;
    std::uint8_t content_meta_type;
    std::uint8_t attributes;
    std::uint8_t reserved[2];
};

// Status: 0 success; -1 invalid pointer/argument; -2 file too large;
// -3 header too small; -4 count out of range; -5 layout out of bounds;
// -6 caller output capacity too small. On -6, summary and required counts
// are returned and no record array is modified, allowing an exact-size retry.
std::int32_t peanuts_cnmt_parse(
    const std::uint8_t* bytes,
    std::size_t size,
    PeanutsCnmtSummaryFfi* summary,
    PeanutsCnmtContentRecordFfi* content_records,
    std::size_t content_capacity,
    std::size_t* out_content_count,
    PeanutsCnmtContentMetaRecordFfi* content_meta_records,
    std::size_t content_meta_capacity,
    std::size_t* out_content_meta_count) noexcept;
}

static_assert(sizeof(PeanutsCnmtSummaryFfi) == 56,
              "Rust CNMT summary ABI mismatch");
static_assert(sizeof(PeanutsCnmtContentRecordFfi) == 64,
              "Rust CNMT content-record ABI mismatch");
static_assert(sizeof(PeanutsCnmtContentMetaRecordFfi) == 16,
              "Rust CNMT content-meta ABI mismatch");
