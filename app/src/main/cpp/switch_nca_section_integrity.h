#pragma once

#include "switch_nca_main_header.h"

#include <array>
#include <cstddef>
#include <cstdint>
#include <limits>

namespace peanuts::content {

enum class NcaSectionIntegrityError : uint8_t {
    None,
    InvalidInput,
    HeaderTooSmall,
    InvalidSectionRange,
    SectionOutOfBounds,
    InvalidFileSystemType,
    UnsupportedHashType,
    UnsupportedEncryptionType,
    AesCtrKeyUnavailable,
    HeaderSignatureUnverified,
    UnsupportedStorageTransform,
    InvalidLayerCount,
    InvalidBlockSize,
    InvalidRegion,
    RegionsOverlap,
    HashRegionTooLarge,
    HashRegionTooSmall,
    AllocationFailure,
    SourceReadFailure,
    MasterHashMismatch,
    DataHashMismatch,
};

struct NcaSectionIntegrityResult {
    static constexpr uint32_t kLayoutDiagnosticAvailable = 1u << 0;
    static constexpr uint32_t kMasterHashesDiagnosticAvailable = 1u << 1;

    NcaSectionIntegrityError error = NcaSectionIntegrityError::None;
    uint64_t blocksVerified = 0;
    uint64_t mismatchBlockIndex = std::numeric_limits<uint64_t>::max();
    uint64_t sectionOffsetBytes = 0;
    uint64_t hashRegionOffsetBytes = 0;
    uint64_t hashRegionSizeBytes = 0;
    uint64_t dataOffsetBytes = 0;
    uint64_t dataSizeBytes = 0;
    std::array<uint8_t, 32> expectedMasterHash{};
    std::array<uint8_t, 32> calculatedMasterHash{};
    uint32_t diagnosticFlags = 0;

    bool hasLayoutDiagnostics() const {
        return (diagnosticFlags & kLayoutDiagnosticAvailable) != 0;
    }
    bool hasMasterHashDiagnostics() const {
        return (diagnosticFlags & kMasterHashesDiagnosticAvailable) != 0;
    }
    bool ok() const { return error == NcaSectionIntegrityError::None; }
};

// Reads exactly 'size' bytes from the selected NCA entry at an entry-relative
// offset. Return true only when the complete requested range was read.
using NcaSectionReadAt = bool (*)(void* context, uint64_t offset,
                                  uint8_t* destination, size_t size);

// Verifies the source-defined NCA HierarchicalSha256Hash layout (HashType 2)
// for a contiguous section. The FsHeader must already have passed the
// section-header SHA-256 check and be the matching 0x200-byte FsHeader.
// When aesCtrPlaintextReads is true, the supplied readAt callback must return
// AES-CTR-decrypted plaintext for each absolute NCA-entry offset. The verifier
// hashes only those plaintext bytes, matching Atmosphère's decrypt-then-hash
// storage layering. AES-XTS, AES-CTR-Ex, skip-layer-hash, SHA3,
// HierarchicalIntegrityHash and transformed sparse/patch/compressed sections
// remain unsupported.
class NcaSectionIntegrityVerifier {
public:
    static constexpr size_t kFsHeaderSize = 0x200;
    static constexpr size_t kHashSize = 0x20;
    static constexpr size_t kHashDataOffset = 0x08;
    static constexpr size_t kHashBlockSizeOffset = 0x28;
    static constexpr size_t kHashLayerCountOffset = 0x2C;
    static constexpr size_t kHashLayerRegionOffset = 0x30;
    static constexpr size_t kRegionSize = 0x10;
    static constexpr size_t kMetaDataHashTypeOffset = 0x05;
    static constexpr size_t kPatchInfoOffset = 0x100;
    static constexpr size_t kIndirectSizeOffset = kPatchInfoOffset + 0x08;
    static constexpr size_t kAesCtrExSizeOffset = kPatchInfoOffset + 0x28;
    static constexpr size_t kSparseInfoOffset = 0x148;
    static constexpr size_t kSparseGenerationOffset = kSparseInfoOffset + 0x28;
    static constexpr size_t kCompressionInfoOffset = 0x178;
    static constexpr uint8_t kHierarchicalSha256Hash = 2;
    static constexpr uint8_t kEncryptionNone = 1;
    static constexpr uint8_t kEncryptionAesCtr = 3;
    static constexpr uint32_t kExpectedHashLayerCount = 2;
    static constexpr uint32_t kMaximumHashBlockSize = 1024u * 1024u;

    static NcaSectionIntegrityResult verifyHierarchicalSha256(
        const uint8_t* fsHeader, size_t fsHeaderSize,
        const NcaFileSystemInfo& fsInfo, uint64_t ncaEntrySize,
        NcaSectionReadAt readAt, void* readContext,
        bool aesCtrPlaintextReads = false);
};

} // namespace peanuts::content
