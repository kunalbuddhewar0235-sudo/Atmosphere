#include "switch_nca_section_integrity.h"

#include <array>
#include <limits>
#include <new>
#include <vector>

#include <vapours/crypto/crypto_sha256_generator.hpp>

namespace peanuts::content {
namespace {

uint32_t readU32(const uint8_t* p) {
    return static_cast<uint32_t>(p[0]) |
           (static_cast<uint32_t>(p[1]) << 8u) |
           (static_cast<uint32_t>(p[2]) << 16u) |
           (static_cast<uint32_t>(p[3]) << 24u);
}

uint16_t readU16(const uint8_t* p) {
    return static_cast<uint16_t>(p[0]) |
           static_cast<uint16_t>(static_cast<uint16_t>(p[1]) << 8u);
}

uint64_t readU64(const uint8_t* p) {
    return static_cast<uint64_t>(readU32(p)) |
           (static_cast<uint64_t>(readU32(p + 4)) << 32u);
}

bool checkedAdd(uint64_t a, uint64_t b, uint64_t& out) {
    if (b > std::numeric_limits<uint64_t>::max() - a) return false;
    out = a + b;
    return true;
}

bool checkedMultiply(uint64_t a, uint64_t b, uint64_t& out) {
    if (a != 0 && b > std::numeric_limits<uint64_t>::max() / a)
        return false;
    out = a * b;
    return true;
}

bool isPowerOfTwo(uint32_t value) {
    return value != 0 && (value & (value - 1u)) == 0;
}

bool hashesEqual(const uint8_t* lhs, const uint8_t* rhs, size_t size) {
    uint8_t difference = 0;
    for (size_t i = 0; i < size; ++i)
        difference |= static_cast<uint8_t>(lhs[i] ^ rhs[i]);
    return difference == 0;
}

void generateSha256(const uint8_t* bytes, size_t size,
                    std::array<uint8_t, NcaSectionIntegrityVerifier::kHashSize>& hash) {
    ams::crypto::Sha256Generator generator{};
    generator.Initialize();
    generator.Update(bytes, size);
    generator.GetHash(hash.data(), hash.size());
}

struct Region {
    uint64_t offset = 0;
    uint64_t size = 0;
    uint64_t end = 0;
};

bool parseRegion(const uint8_t* header, size_t index, Region& region) {
    const uint8_t* const raw =
        header + NcaSectionIntegrityVerifier::kHashLayerRegionOffset +
        index * NcaSectionIntegrityVerifier::kRegionSize;
    region.offset = readU64(raw);
    region.size = readU64(raw + 8);
    if (region.size == 0 ||
        region.offset > static_cast<uint64_t>(std::numeric_limits<int64_t>::max()) ||
        region.size > static_cast<uint64_t>(std::numeric_limits<int64_t>::max()) ||
        !checkedAdd(region.offset, region.size, region.end)) {
        return false;
    }
    return true;
}

} // namespace

NcaSectionIntegrityResult NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
    const uint8_t* fsHeader, size_t fsHeaderSize,
    const NcaFileSystemInfo& fsInfo, uint64_t ncaEntrySize,
    NcaSectionReadAt readAt, void* readContext,
    bool aesCtrPlaintextReads) {
    if (fsHeader == nullptr || readAt == nullptr)
        return {NcaSectionIntegrityError::InvalidInput};
    if (fsHeaderSize < kFsHeaderSize)
        return {NcaSectionIntegrityError::HeaderTooSmall};

    if (fsHeader[2] > 1u)
        return {NcaSectionIntegrityError::InvalidFileSystemType};
    if (fsHeader[3] != kHierarchicalSha256Hash)
        return {NcaSectionIntegrityError::UnsupportedHashType};
    if (aesCtrPlaintextReads) {
        if (fsHeader[4] != kEncryptionAesCtr)
            return {NcaSectionIntegrityError::UnsupportedEncryptionType};
    } else if (fsHeader[4] != kEncryptionNone) {
        return {NcaSectionIntegrityError::UnsupportedEncryptionType};
    }

    // Reject storage transformations which must be applied before the
    // hierarchical hash layer. This verifier handles contiguous sections;
    // reads must already be plaintext (raw reads for None, CTR callback for AesCtr).
    if (fsHeader[kMetaDataHashTypeOffset] != 0 ||
        readU64(fsHeader + kIndirectSizeOffset) != 0 ||
        readU64(fsHeader + kAesCtrExSizeOffset) != 0 ||
        readU16(fsHeader + kSparseGenerationOffset) != 0 ||
        readU64(fsHeader + kSparseInfoOffset) != 0 ||
        readU64(fsHeader + kSparseInfoOffset + 8) != 0 ||
        readU64(fsHeader + kCompressionInfoOffset) != 0 ||
        readU64(fsHeader + kCompressionInfoOffset + 8) != 0) {
        return {NcaSectionIntegrityError::UnsupportedStorageTransform};
    }

    const uint64_t startSector = fsInfo.startSector;
    const uint64_t endSector = fsInfo.endSector;
    if (startSector == 0 || endSector <= startSector)
        return {NcaSectionIntegrityError::InvalidSectionRange};

    uint64_t sectionOffset = 0;
    uint64_t sectionSize = 0;
    uint64_t sectionEnd = 0;
    if (!checkedMultiply(startSector, 0x200u, sectionOffset) ||
        !checkedMultiply(endSector - startSector, 0x200u, sectionSize) ||
        !checkedAdd(sectionOffset, sectionSize, sectionEnd) ||
        sectionEnd > ncaEntrySize) {
        return {NcaSectionIntegrityError::SectionOutOfBounds};
    }

    const uint32_t blockSize = readU32(fsHeader + kHashBlockSizeOffset);
    if (!isPowerOfTwo(blockSize) || blockSize < kHashSize ||
        blockSize > kMaximumHashBlockSize || (blockSize % kHashSize) != 0) {
        return {NcaSectionIntegrityError::InvalidBlockSize};
    }

    if (readU32(fsHeader + kHashLayerCountOffset) != kExpectedHashLayerCount)
        return {NcaSectionIntegrityError::InvalidLayerCount};

    Region hashRegion{};
    Region dataRegion{};
    if (!parseRegion(fsHeader, 0, hashRegion) ||
        !parseRegion(fsHeader, 1, dataRegion) ||
        hashRegion.end > sectionSize || dataRegion.end > sectionSize) {
        return {NcaSectionIntegrityError::InvalidRegion};
    }
    if (hashRegion.offset < dataRegion.end &&
        dataRegion.offset < hashRegion.end) {
        return {NcaSectionIntegrityError::RegionsOverlap};
    }
    if (hashRegion.size > blockSize)
        return {NcaSectionIntegrityError::HashRegionTooLarge};
    if ((hashRegion.size % kHashSize) != 0)
        return {NcaSectionIntegrityError::InvalidRegion};

    const uint64_t blockCount =
        dataRegion.size / blockSize +
        ((dataRegion.size % blockSize) != 0 ? 1u : 0u);
    uint64_t requiredHashBytes = 0;
    if (!checkedMultiply(blockCount, kHashSize, requiredHashBytes) ||
        requiredHashBytes > hashRegion.size) {
        return {NcaSectionIntegrityError::HashRegionTooSmall};
    }

    uint64_t absoluteHashOffset = 0;
    uint64_t absoluteDataOffset = 0;
    if (!checkedAdd(sectionOffset, hashRegion.offset, absoluteHashOffset) ||
        !checkedAdd(sectionOffset, dataRegion.offset, absoluteDataOffset)) {
        return {NcaSectionIntegrityError::InvalidRegion};
    }

    try {
        std::vector<uint8_t> hashBytes(static_cast<size_t>(hashRegion.size));
        std::vector<uint8_t> blockBytes(blockSize);

        if (!readAt(readContext, absoluteHashOffset, hashBytes.data(),
                    hashBytes.size())) {
            return {NcaSectionIntegrityError::SourceReadFailure};
        }

        std::array<uint8_t, kHashSize> calculatedHash{};
        generateSha256(hashBytes.data(), hashBytes.size(), calculatedHash);
        if (!hashesEqual(calculatedHash.data(),
                         fsHeader + kHashDataOffset, calculatedHash.size())) {
            return {NcaSectionIntegrityError::MasterHashMismatch};
        }

        uint64_t blocksVerified = 0;
        for (uint64_t blockIndex = 0; blockIndex < blockCount; ++blockIndex) {
            uint64_t blockOffset = 0;
            uint64_t absoluteBlockOffset = 0;
            if (!checkedMultiply(blockIndex, blockSize, blockOffset) ||
                !checkedAdd(absoluteDataOffset, blockOffset,
                            absoluteBlockOffset)) {
                return {NcaSectionIntegrityError::InvalidRegion,
                        blocksVerified};
            }

            const uint64_t remaining = dataRegion.size - blockOffset;
            const size_t currentSize = static_cast<size_t>(
                remaining < blockSize ? remaining : blockSize);
            if (!readAt(readContext, absoluteBlockOffset, blockBytes.data(),
                        currentSize)) {
                return {NcaSectionIntegrityError::SourceReadFailure,
                        blocksVerified};
            }

            generateSha256(blockBytes.data(), currentSize, calculatedHash);
            const size_t expectedOffset =
                static_cast<size_t>(blockIndex * kHashSize);
            if (!hashesEqual(calculatedHash.data(),
                             hashBytes.data() + expectedOffset,
                             calculatedHash.size())) {
                return {NcaSectionIntegrityError::DataHashMismatch,
                        blocksVerified, blockIndex};
            }
            ++blocksVerified;
        }

        NcaSectionIntegrityResult completed{};
        completed.error = NcaSectionIntegrityError::None;
        completed.blocksVerified = blocksVerified;
        completed.sectionOffsetBytes = sectionOffset;
        completed.dataOffsetBytes = absoluteDataOffset;
        completed.dataSizeBytes = dataRegion.size;
        return completed;
    } catch (const std::bad_alloc&) {
        return {NcaSectionIntegrityError::AllocationFailure};
    }
}

} // namespace peanuts::content
