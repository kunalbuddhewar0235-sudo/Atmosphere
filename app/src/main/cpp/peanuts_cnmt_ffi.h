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
    // Zero for retail production metadata: its embedded value is copied from
    // the development counterpart, not a self-hash of the retail bytes.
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
// Development-form CNMT only; this self-hash is not a retail CNMT
// authenticity check. Retail data is authenticated by NCA Sign1 plus its
// containing section's HierarchicalSha256 tree.
// Development-form self-hash helper only; declared by the Rust core when
// built with the `development-cnmt-digest` feature (not in Android retail builds).
std::int32_t peanuts_cnmt_digest_verify(
    const std::uint8_t* bytes,
    std::size_t size,
    std::size_t* hashed_bytes) noexcept;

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

struct PeanutsCnmtPackageEntryFfi {
    const std::uint8_t* name;
    std::size_t name_bytes;
    std::uint64_t size;
};

struct PeanutsCnmtCatalogResultFfi {
    std::int32_t error;
    std::uint32_t reserved;
    std::size_t failing_record_index;
    std::size_t content_record_count;
    std::size_t matched_content_record_count;
};

struct PeanutsCnmtExtendedHeaderInputFfi {
    std::uint8_t content_meta_type;
    std::uint8_t reserved;
    std::uint16_t extended_header_size;
    std::size_t content_count;
    std::size_t content_meta_count;
    std::size_t opaque_extended_data_bytes;
};

struct PeanutsCnmtExtendedMetadataSummaryFfi {
    std::uint8_t content_meta_type;
    std::uint8_t recognized_type;
    std::uint8_t extended_header_validated;
    std::uint8_t extended_data_size_validated;
    std::uint8_t nested_extended_data_validated;
    std::uint8_t extended_data_opaque;
    std::uint8_t reserved[2];
    std::uint64_t application_id;
    std::uint64_t patch_id;
    std::uint64_t data_patch_id;
    std::uint32_t required_system_version;
    std::uint32_t required_application_version;
    std::uint8_t content_accessibilities;
    std::uint8_t reserved2[3];
    std::uint32_t declared_extended_data_size;
    std::uint32_t system_update_data_version;
    std::uint32_t firmware_variation_count;
    std::uint32_t firmware_variation_meta_count;
    std::uint32_t patch_history_count;
    std::uint32_t patch_delta_history_count;
    std::uint32_t patch_delta_count;
    std::uint32_t patch_fragment_set_count;
    std::uint32_t patch_history_content_count;
    std::uint32_t patch_delta_content_count;
    std::uint32_t patch_fragment_indicator_count;
};

struct PeanutsCnmtPatchExtendedDataSummaryFfi {
    std::uint32_t history_count;
    std::uint32_t delta_history_count;
    std::uint32_t delta_count;
    std::uint32_t fragment_set_count;
    std::uint32_t history_content_count;
    std::uint32_t delta_content_count;
    std::uint32_t fragment_indicator_count;
};

// Catalog statuses match CnmtPackageCatalogError: 0 success, 1 invalid input,
// 2 invalid record size, 3 duplicate CNMT content ID, 4 missing package NCA,
// 5 duplicate package NCA name, 6 size mismatch, 7 allocation failure.
extern "C" {
std::int32_t peanuts_cnmt_extended_header_parse(
    const std::uint8_t* bytes,
    std::size_t size,
    const PeanutsCnmtExtendedHeaderInputFfi* input,
    PeanutsCnmtExtendedMetadataSummaryFfi* output) noexcept;

std::int32_t peanuts_cnmt_patch_extended_data_validate(
    const std::uint8_t* bytes,
    std::size_t size,
    PeanutsCnmtPatchExtendedDataSummaryFfi* output) noexcept;

std::int32_t peanuts_cnmt_make_nca_entry_name(
    const std::uint8_t* content_id, std::uint8_t* output_name) noexcept;

std::int32_t peanuts_cnmt_verify_package_catalog(
    const PeanutsCnmtPackageEntryFfi* package_entries,
    std::size_t package_entry_count,
    const PeanutsCnmtContentRecordFfi* content_records,
    std::size_t content_record_count,
    PeanutsCnmtCatalogResultFfi* output) noexcept;

}
static_assert(sizeof(PeanutsCnmtPackageEntryFfi) == 24,
              "Rust CNMT package-entry ABI mismatch");
static_assert(sizeof(PeanutsCnmtCatalogResultFfi) == 32,
              "Rust CNMT catalog-result ABI mismatch");
static_assert(sizeof(PeanutsCnmtExtendedHeaderInputFfi) == 32,
              "Rust CNMT extended-header input ABI mismatch");
static_assert(sizeof(PeanutsCnmtExtendedMetadataSummaryFfi) == 88,
              "Rust CNMT extended-header summary ABI mismatch");
static_assert(sizeof(PeanutsCnmtPatchExtendedDataSummaryFfi) == 28,
              "Rust CNMT PatchMetaExtendedData ABI mismatch");
