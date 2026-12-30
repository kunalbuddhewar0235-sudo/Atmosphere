#include "switch_nca_section_integrity.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <cstring>
#include <limits>
#include <vector>

#include <vapours/crypto/crypto_sha256_generator.hpp>

using namespace peanuts::content;

namespace {

constexpr uint64_t kSectionOffset = 0xC00;
constexpr uint64_t kSectionSize = 0x5000;
constexpr uint32_t kBlockSize = 0x400;
constexpr uint64_t kHashOffset = 0x200;
constexpr uint64_t kDataOffset = 0x1000;
constexpr uint64_t kDataSize = 0x805;
constexpr size_t kHashBytes = 3 * NcaSectionIntegrityVerifier::kHashSize;

void putU32(uint8_t* p, uint32_t value) {
    for (size_t i = 0; i < 4; ++i)
        p[i] = static_cast<uint8_t>(value >> (i * 8u));
}

void putU16(uint8_t* p, uint16_t value) {
    p[0] = static_cast<uint8_t>(value);
    p[1] = static_cast<uint8_t>(value >> 8u);
}

void putU64(uint8_t* p, uint64_t value) {
    for (size_t i = 0; i < 8; ++i)
        p[i] = static_cast<uint8_t>(value >> (i * 8u));
}

void hashBytes(const uint8_t* bytes, size_t size, uint8_t* output) {
    ams::crypto::Sha256Generator generator{};
    generator.Initialize();
    generator.Update(bytes, size);
    generator.GetHash(output, NcaSectionIntegrityVerifier::kHashSize);
}

struct Fixture {
    std::vector<uint8_t> nca;
    std::array<uint8_t, NcaSectionIntegrityVerifier::kFsHeaderSize> fsHeader{};
    NcaFileSystemInfo fsInfo{6, 6 + static_cast<uint32_t>(kSectionSize / 0x200), 0, 0};

    Fixture() : nca(static_cast<size_t>(kSectionOffset + kSectionSize), 0) {
        fsHeader[2] = 1; // PartitionFs.
        fsHeader[3] = NcaSectionIntegrityVerifier::kHierarchicalSha256Hash;
        fsHeader[4] = NcaSectionIntegrityVerifier::kEncryptionNone;
        putU32(fsHeader.data() + NcaSectionIntegrityVerifier::kHashBlockSizeOffset,
               kBlockSize);
        putU32(fsHeader.data() + NcaSectionIntegrityVerifier::kHashLayerCountOffset,
               NcaSectionIntegrityVerifier::kExpectedHashLayerCount);

        uint8_t* const region0 =
            fsHeader.data() + NcaSectionIntegrityVerifier::kHashLayerRegionOffset;
        putU64(region0, kHashOffset);
        putU64(region0 + 8, kHashBytes);
        uint8_t* const region1 = region0 + NcaSectionIntegrityVerifier::kRegionSize;
        putU64(region1, kDataOffset);
        putU64(region1 + 8, kDataSize);

        uint8_t* const section = nca.data() + kSectionOffset;
        for (size_t i = 0; i < kDataSize; ++i)
            section[kDataOffset + i] = static_cast<uint8_t>((i * 37u + 11u) & 0xFFu);

        uint64_t remaining = kDataSize;
        uint64_t offset = 0;
        size_t digestOffset = 0;
        while (remaining > 0) {
            const size_t current = static_cast<size_t>(
                remaining < kBlockSize ? remaining : kBlockSize);
            hashBytes(section + kDataOffset + offset, current,
                      section + kHashOffset + digestOffset);
            remaining -= current;
            offset += current;
            digestOffset += NcaSectionIntegrityVerifier::kHashSize;
        }

        hashBytes(section + kHashOffset, kHashBytes,
                  fsHeader.data() + NcaSectionIntegrityVerifier::kHashDataOffset);
    }
};

bool readAt(void* context, uint64_t offset, uint8_t* destination, size_t size) {
    const auto* source = static_cast<const std::vector<uint8_t>*>(context);
    if (source == nullptr || destination == nullptr ||
        offset > source->size() || size > source->size() - offset) {
        return false;
    }
    std::memcpy(destination, source->data() + offset, size);
    return true;
}

bool failRead(void*, uint64_t, uint8_t*, size_t) {
    return false;
}

void testVerifiesValidSectionAndPartialFinalBlock() {
    Fixture fixture;
    const auto result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        fixture.fsHeader.data(), fixture.fsHeader.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.ok());
    assert(result.blocksVerified == 3);
    assert(result.mismatchBlockIndex == std::numeric_limits<uint64_t>::max());
    assert(result.hasLayoutDiagnostics());
    assert(result.hasMasterHashDiagnostics());
    assert(result.sectionOffsetBytes == kSectionOffset);
    assert(result.hashRegionOffsetBytes == kSectionOffset + kHashOffset);
    assert(result.hashRegionSizeBytes == kHashBytes);
    assert(result.dataOffsetBytes == kSectionOffset + kDataOffset);
    assert(result.dataSizeBytes == kDataSize);
    assert(result.expectedMasterHash == result.calculatedMasterHash);
}

void testVerifiesOneSectorSectionWithDistinctFsInfoFields() {
    constexpr uint64_t sectionOffset = 0xC00;
    constexpr uint64_t entrySize = 0xE00;
    constexpr size_t sectionSize = 0x200;
    constexpr size_t hashSize = NcaSectionIntegrityVerifier::kHashSize;
    std::vector<uint8_t> nca(static_cast<size_t>(entrySize), 0);
    std::array<uint8_t, NcaSectionIntegrityVerifier::kFsHeaderSize> header{};
    header[2] = 1;
    header[3] = NcaSectionIntegrityVerifier::kHierarchicalSha256Hash;
    header[4] = NcaSectionIntegrityVerifier::kEncryptionNone;
    putU32(header.data() + NcaSectionIntegrityVerifier::kHashBlockSizeOffset,
           static_cast<uint32_t>(sectionSize));
    putU32(header.data() + NcaSectionIntegrityVerifier::kHashLayerCountOffset,
           NcaSectionIntegrityVerifier::kExpectedHashLayerCount);
    uint8_t* const region0 = header.data() + NcaSectionIntegrityVerifier::kHashLayerRegionOffset;
    putU64(region0, 0);
    putU64(region0 + 8, hashSize);
    uint8_t* const region1 = region0 + NcaSectionIntegrityVerifier::kRegionSize;
    putU64(region1, hashSize);
    putU64(region1 + 8, sectionSize - hashSize);

    NcaFileSystemInfo info{6, 7, 1, 0xA1B2C3D4u};
    uint8_t* const section = nca.data() + sectionOffset;
    for (size_t i = hashSize; i < sectionSize; ++i)
        section[i] = static_cast<uint8_t>((i * 37u + 11u) & 0xFFu);
    hashBytes(section + hashSize, sectionSize - hashSize, section);
    hashBytes(section, hashSize, header.data() + NcaSectionIntegrityVerifier::kHashDataOffset);

    const auto result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        header.data(), header.size(), info, entrySize, readAt, &nca);
    assert(result.ok());
    assert(result.blocksVerified == 1);
    assert(info.startSector == 6 && info.endSector == 7);
    assert(info.hashSectors == 1 && info.reserved == 0xA1B2C3D4u);
    assert(result.sectionOffsetBytes == sectionOffset);
    assert(result.hashRegionOffsetBytes == sectionOffset);
    assert(result.hashRegionSizeBytes == hashSize);
    assert(result.dataOffsetBytes == sectionOffset + hashSize);
    assert(result.dataSizeBytes == sectionSize - hashSize);
    assert(result.expectedMasterHash == result.calculatedMasterHash);
}

void testVerifiesAesCtrSectionFromPlaintextReadCallback() {
    Fixture fixture;
    auto header = fixture.fsHeader;
    header[4] = NcaSectionIntegrityVerifier::kEncryptionAesCtr;

    // readAt stands in for the decrypting storage adapter: the test fixture
    // already contains plaintext. The AES-CTR mode is accepted only when the
    // caller explicitly guarantees plaintext reads.
    const auto result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        header.data(), header.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca, true);
    assert(result.ok());
    assert(result.blocksVerified == 3);

    const auto untrustedRawRead = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        header.data(), header.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca, false);
    assert(untrustedRawRead.error ==
           NcaSectionIntegrityError::UnsupportedEncryptionType);

    header[4] = NcaSectionIntegrityVerifier::kEncryptionNone;
    const auto wrongHeaderMode = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        header.data(), header.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca, true);
    assert(wrongHeaderMode.error ==
           NcaSectionIntegrityError::UnsupportedEncryptionType);
}

void testRejectsCorruptDataAndIdentifiesBlock() {
    Fixture fixture;
    fixture.nca[kSectionOffset + kDataOffset + kBlockSize + 7] ^= 0x80;
    const auto result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        fixture.fsHeader.data(), fixture.fsHeader.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.error == NcaSectionIntegrityError::DataHashMismatch);
    assert(result.blocksVerified == 1);
    assert(result.mismatchBlockIndex == 1);
    assert(result.hasMasterHashDiagnostics());
    assert(result.expectedMasterHash == result.calculatedMasterHash);
}

void testRejectsCorruptMasterHashLayer() {
    Fixture fixture;
    fixture.nca[kSectionOffset + kHashOffset + 3] ^= 0x01;
    const auto result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        fixture.fsHeader.data(), fixture.fsHeader.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.error == NcaSectionIntegrityError::MasterHashMismatch);
    assert(result.blocksVerified == 0);
    assert(result.hasLayoutDiagnostics());
    assert(result.hasMasterHashDiagnostics());
    assert(result.sectionOffsetBytes == kSectionOffset);
    assert(result.hashRegionOffsetBytes == kSectionOffset + kHashOffset);
    assert(result.hashRegionSizeBytes == kHashBytes);
    assert(result.dataOffsetBytes == kSectionOffset + kDataOffset);
    assert(result.dataSizeBytes == kDataSize);
    assert(result.expectedMasterHash != result.calculatedMasterHash);
}

void testRejectsUnsupportedOrMalformedHeaders() {
    Fixture fixture;
    auto header = fixture.fsHeader;
    header[3] = 5;
    auto result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        header.data(), header.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.error == NcaSectionIntegrityError::UnsupportedHashType);

    header = fixture.fsHeader;
    header[4] = 3;
    result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        header.data(), header.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.error == NcaSectionIntegrityError::UnsupportedEncryptionType);

    header = fixture.fsHeader;
    putU32(header.data() + NcaSectionIntegrityVerifier::kHashBlockSizeOffset, 0);
    result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        header.data(), header.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.error == NcaSectionIntegrityError::InvalidBlockSize);

    header = fixture.fsHeader;
    putU32(header.data() + NcaSectionIntegrityVerifier::kHashLayerCountOffset, 3);
    result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        header.data(), header.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.error == NcaSectionIntegrityError::InvalidLayerCount);

    header = fixture.fsHeader;
    header[NcaSectionIntegrityVerifier::kMetaDataHashTypeOffset] = 1;
    result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        header.data(), header.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.error == NcaSectionIntegrityError::UnsupportedStorageTransform);

    header = fixture.fsHeader;
    putU64(header.data() + NcaSectionIntegrityVerifier::kIndirectSizeOffset, 0x80);
    result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        header.data(), header.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.error == NcaSectionIntegrityError::UnsupportedStorageTransform);

    header = fixture.fsHeader;
    putU16(header.data() + NcaSectionIntegrityVerifier::kSparseGenerationOffset, 1);
    result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        header.data(), header.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.error == NcaSectionIntegrityError::UnsupportedStorageTransform);

    header = fixture.fsHeader;
    putU64(header.data() + NcaSectionIntegrityVerifier::kCompressionInfoOffset, 0x100);
    putU64(header.data() + NcaSectionIntegrityVerifier::kCompressionInfoOffset + 8, 0x200);
    result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        header.data(), header.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.error == NcaSectionIntegrityError::UnsupportedStorageTransform);
}

void testRejectsOverlappingAndOutOfBoundsRegions() {
    Fixture fixture;
    auto header = fixture.fsHeader;
    uint8_t* region1 = header.data() +
        NcaSectionIntegrityVerifier::kHashLayerRegionOffset +
        NcaSectionIntegrityVerifier::kRegionSize;
    putU64(region1, kHashOffset + 8);
    auto result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        header.data(), header.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.error == NcaSectionIntegrityError::RegionsOverlap);

    header = fixture.fsHeader;
    putU64(header.data() + NcaSectionIntegrityVerifier::kHashLayerRegionOffset,
           kSectionSize - 8);
    putU64(header.data() + NcaSectionIntegrityVerifier::kHashLayerRegionOffset + 8,
           0x40);
    result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        header.data(), header.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.error == NcaSectionIntegrityError::InvalidRegion);
}

void testRejectsInvalidRangesAndReadFailures() {
    Fixture fixture;
    NcaFileSystemInfo invalid = fixture.fsInfo;
    invalid.endSector = invalid.startSector;
    auto result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        fixture.fsHeader.data(), fixture.fsHeader.size(), invalid,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.error == NcaSectionIntegrityError::InvalidSectionRange);

    result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        fixture.fsHeader.data(), fixture.fsHeader.size(), fixture.fsInfo,
        fixture.nca.size(), failRead, nullptr);
    assert(result.error == NcaSectionIntegrityError::SourceReadFailure);

    result = NcaSectionIntegrityVerifier::verifyHierarchicalSha256(
        nullptr, fixture.fsHeader.size(), fixture.fsInfo,
        fixture.nca.size(), readAt, &fixture.nca);
    assert(result.error == NcaSectionIntegrityError::InvalidInput);
}

} // namespace

int main() {
    testVerifiesValidSectionAndPartialFinalBlock();
    testVerifiesOneSectorSectionWithDistinctFsInfoFields();
    testVerifiesAesCtrSectionFromPlaintextReadCallback();
    testRejectsCorruptDataAndIdentifiesBlock();
    testRejectsCorruptMasterHashLayer();
    testRejectsUnsupportedOrMalformedHeaders();
    testRejectsOverlappingAndOutOfBoundsRegions();
    testRejectsInvalidRangesAndReadFailures();
    return 0;
}
