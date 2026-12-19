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

} // extern "C"

static_assert(sizeof(PeanutsNcaFileSystemInfoFfi) == 16,
              "Rust NCA filesystem-info ABI mismatch");
static_assert(sizeof(PeanutsNcaSectionIntegrityResultFfi) == 48,
              "Rust NCA section-integrity result ABI mismatch");
