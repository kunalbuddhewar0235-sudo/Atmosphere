#pragma once

#include <cstddef>
#include <cstdint>

extern "C" {

struct PeanutsNcaFileSystemInfoFfi {
    std::uint32_t start_sector;
    std::uint32_t end_sector;
    std::uint32_t hash_sectors;
    std::uint32_t reserved;
};

struct PeanutsNcaSectionIntegrityResultFfi {
    std::int32_t error;
    std::uint32_t reserved;
    std::uint64_t blocks_verified;
    std::uint64_t mismatch_block_index;
    std::uint64_t section_offset_bytes;
    std::uint64_t data_offset_bytes;
    std::uint64_t data_size_bytes;
    std::uint64_t hash_region_offset_bytes;
    std::uint64_t hash_region_size_bytes;
    std::uint8_t expected_master_hash[32];
    std::uint8_t calculated_master_hash[32];
    std::uint32_t diagnostic_flags;
    std::uint32_t reserved_diagnostics;
};

struct PeanutsNcaMainHeaderMetadataFfi {
    std::uint8_t format_version;
    std::uint8_t distribution_type;
    std::uint8_t content_type;
    std::uint8_t key_generation;
    std::uint8_t key_generation2;
    std::uint8_t proper_key_generation;
    std::uint8_t key_index;
    std::uint8_t header_signature_key_generation;
    std::uint64_t content_size;
    std::uint64_t program_id;
    std::uint32_t content_index;
    std::uint32_t sdk_addon_version;
    std::uint8_t has_rights_id;
    std::uint8_t reserved[3];
    std::uint32_t section_count;
    std::uint8_t rights_id[16];
    PeanutsNcaFileSystemInfoFfi file_systems[4];
};

typedef std::uint8_t (*PeanutsNcaSectionReadAtFfi)(
    void* context,
    std::uint64_t offset,
    std::uint8_t* destination,
    std::size_t size);

std::int32_t peanuts_nca_section_integrity_verify(
    const std::uint8_t* fs_header,
    std::size_t fs_header_size,
    const PeanutsNcaFileSystemInfoFfi* fs_info,
    std::uint64_t nca_entry_size,
    PeanutsNcaSectionReadAtFfi read_at,
    void* read_context,
    std::uint8_t aes_ctr_plaintext_reads,
    PeanutsNcaSectionIntegrityResultFfi* output) noexcept;

std::int32_t peanuts_nca_main_header_parse_decrypted(
    const std::uint8_t* header,
    std::size_t header_size,
    std::uint64_t nca_entry_size,
    PeanutsNcaMainHeaderMetadataFfi* output) noexcept;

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

} // extern "C"

static_assert(sizeof(PeanutsNcaFileSystemInfoFfi) == 16,
              "Rust NCA filesystem-info ABI mismatch");
static_assert(offsetof(PeanutsNcaFileSystemInfoFfi, start_sector) == 0);
static_assert(offsetof(PeanutsNcaFileSystemInfoFfi, end_sector) == 4);
static_assert(offsetof(PeanutsNcaFileSystemInfoFfi, hash_sectors) == 8);
static_assert(offsetof(PeanutsNcaFileSystemInfoFfi, reserved) == 12);
static_assert(sizeof(PeanutsNcaSectionIntegrityResultFfi) == 136,
              "Rust NCA section-integrity result ABI mismatch");
static_assert(offsetof(PeanutsNcaSectionIntegrityResultFfi, error) == 0);
static_assert(offsetof(PeanutsNcaSectionIntegrityResultFfi, blocks_verified) == 8);
static_assert(offsetof(PeanutsNcaSectionIntegrityResultFfi, mismatch_block_index) == 16);
static_assert(offsetof(PeanutsNcaSectionIntegrityResultFfi, section_offset_bytes) == 24);
static_assert(offsetof(PeanutsNcaSectionIntegrityResultFfi, data_offset_bytes) == 32);
static_assert(offsetof(PeanutsNcaSectionIntegrityResultFfi, data_size_bytes) == 40);
static_assert(offsetof(PeanutsNcaSectionIntegrityResultFfi, hash_region_offset_bytes) == 48);
static_assert(offsetof(PeanutsNcaSectionIntegrityResultFfi, hash_region_size_bytes) == 56);
static_assert(offsetof(PeanutsNcaSectionIntegrityResultFfi, expected_master_hash) == 64);
static_assert(offsetof(PeanutsNcaSectionIntegrityResultFfi, calculated_master_hash) == 96);
static_assert(offsetof(PeanutsNcaSectionIntegrityResultFfi, diagnostic_flags) == 128);
static_assert(offsetof(PeanutsNcaSectionIntegrityResultFfi, reserved_diagnostics) == 132);
static_assert(offsetof(PeanutsNcaSectionIntegrityResultFfi, reserved) == 4);
static_assert(sizeof(PeanutsNcaMainHeaderMetadataFfi) == 120,
              "Rust NCA main-header metadata ABI mismatch");
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, content_size) == 8);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, program_id) == 16);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, content_index) == 24);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, sdk_addon_version) == 28);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, has_rights_id) == 32);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, section_count) == 36);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, rights_id) == 40);
static_assert(offsetof(PeanutsNcaMainHeaderMetadataFfi, file_systems) == 56);
