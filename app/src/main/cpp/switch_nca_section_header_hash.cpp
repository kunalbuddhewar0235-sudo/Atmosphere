#include "switch_nca_section_header_hash.h"

#include <algorithm>
#include <array>

#include <vapours/crypto/crypto_sha256_generator.hpp>

namespace peanuts::content {
namespace {

constexpr size_t kDecryptedHeaderRegionSize = 0xC00;
constexpr size_t kMainHeaderSize = 0x400;
constexpr size_t kSectionHeaderSize = 0x200;
constexpr size_t kSectionHeaderCount = 4;
constexpr size_t kSectionHeaderHashOffset = 0x280;
constexpr size_t kSha256Size = 0x20;

bool isSectionPresent(const NcaFileSystemInfo& info) {
    return info.startSector != 0 || info.endSector != 0;
}

} // namespace

NcaSectionHeaderHashVerificationResult verifyNcaSectionHeaderHashes(
    const uint8_t* decryptedHeaderRegion,
    size_t regionSize,
    const NcaMainHeaderMetadata& metadata) {
    using Result = NcaSectionHeaderHashVerificationResult;
    using Status = NcaSectionHeaderHashStatus;

    if (decryptedHeaderRegion == nullptr)
        return {Status::InvalidInput};
    if (regionSize < kDecryptedHeaderRegionSize)
        return {Status::HeaderRegionTooSmall};
    if (metadata.sectionCount > kSectionHeaderCount)
        return {Status::MetadataMismatch};

    size_t presentCount = 0;
    for (size_t i = 0; i < kSectionHeaderCount; ++i) {
        const auto& info = metadata.fileSystems[i];
        if (!isSectionPresent(info)) continue;
        if (info.startSector == 0 || info.endSector == 0 ||
            info.startSector >= info.endSector) {
            return {Status::MetadataMismatch};
        }
        ++presentCount;
    }
    if (presentCount != metadata.sectionCount)
        return {Status::MetadataMismatch};
    if (presentCount == 0)
        return {Status::NoSections, 0, 0, Result::kNoSection};

    // Do not publish partial verification. If any slot mismatches, the
    // caller receives a single failed result with zero verified sections.
    for (size_t i = 0; i < kSectionHeaderCount; ++i) {
        if (!isSectionPresent(metadata.fileSystems[i])) continue;

        const uint8_t* const sectionHeader =
            decryptedHeaderRegion + kMainHeaderSize + i * kSectionHeaderSize;
        const uint8_t* const expectedHash =
            decryptedHeaderRegion + kSectionHeaderHashOffset + i * kSha256Size;

        std::array<uint8_t, kSha256Size> actualHash{};
        ams::crypto::Sha256Generator generator;
        generator.Initialize();
        generator.Update(sectionHeader, kSectionHeaderSize);
        generator.GetHash(actualHash.data(), actualHash.size());

        if (!std::equal(actualHash.begin(), actualHash.end(), expectedHash))
            return {Status::HashMismatch, presentCount, 0, i};
    }

    return {Status::Verified, presentCount, presentCount, Result::kNoSection};
}

} // namespace peanuts::content
