#include "switch_nca_meta_reader.h"

#include <algorithm>
#include <array>
#include <cassert>
#include <cstdint>
#include <cstring>
#include <string>
#include <utility>
#include <vector>

#include <vapours/crypto/crypto_sha256_generator.hpp>

using namespace peanuts::content;

namespace {

class MemorySource final : public ReadOnlyByteSource {
public:
    explicit MemorySource(std::vector<uint8_t> bytes)
        : bytes_(std::move(bytes)) {}

    uint64_t size() const override { return bytes_.size(); }
    bool isStable() const override { return stable_; }
    bool readAt(uint64_t offset, uint8_t* destination, size_t count) const override {
        if (!stable_ || (count != 0 && destination == nullptr) ||
            offset > bytes_.size() ||
            count > bytes_.size() - static_cast<size_t>(offset)) {
            return false;
        }
        if (count != 0)
            std::copy_n(bytes_.data() + static_cast<size_t>(offset), count, destination);
        return true;
    }
    void invalidate() { stable_ = false; }

private:
    std::vector<uint8_t> bytes_;
    bool stable_ = true;
};

void put16(std::vector<uint8_t>& bytes, size_t offset, uint16_t value) {
    bytes[offset] = static_cast<uint8_t>(value);
    bytes[offset + 1] = static_cast<uint8_t>(value >> 8u);
}

void put32(std::vector<uint8_t>& bytes, size_t offset, uint32_t value) {
    for (size_t i = 0; i < 4; ++i)
        bytes[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
}
void put64(std::vector<uint8_t>& bytes, size_t offset, uint64_t value) {
    for (size_t i = 0; i < 8; ++i)
        bytes[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
}

struct PfsFile {
    std::string name;
    std::vector<uint8_t> bytes;
};

std::vector<uint8_t> makePfs0(const std::vector<PfsFile>& files) {
    std::vector<uint8_t> strings;
    size_t dataSize = 0;
    for (const auto& file : files) {
        strings.insert(strings.end(), file.name.begin(), file.name.end());
        strings.push_back(0);
        dataSize += file.bytes.size();
    }
    const size_t dataStart = 0x10 + files.size() * 0x18 + strings.size();
    std::vector<uint8_t> output(dataStart + dataSize, 0);
    output[0] = 'P'; output[1] = 'F'; output[2] = 'S'; output[3] = '0';
    put32(output, 4, static_cast<uint32_t>(files.size()));
    put32(output, 8, static_cast<uint32_t>(strings.size()));

    size_t nameOffset = 0;
    size_t dataOffset = 0;
    for (size_t i = 0; i < files.size(); ++i) {
        const auto& file = files[i];
        const size_t record = 0x10 + i * 0x18;
        put64(output, record, dataOffset);
        put64(output, record + 8, file.bytes.size());
        put32(output, record + 16, static_cast<uint32_t>(nameOffset));
        if (!file.bytes.empty()) {
            std::copy(file.bytes.begin(), file.bytes.end(),
                      output.begin() + dataStart + dataOffset);
        }
        nameOffset += file.name.size() + 1u;
        dataOffset += file.bytes.size();
    }
    std::copy(strings.begin(), strings.end(),
              output.begin() + 0x10 + files.size() * 0x18);
    return output;
}

void finalizeCnmtDigest(std::vector<uint8_t>& bytes) {
    assert(bytes.size() >= CnmtReader::kDigestSize);
    const size_t payloadSize = bytes.size() - CnmtReader::kDigestSize;
    ams::crypto::Sha256Generator generator{};
    generator.Initialize();
    generator.Update(bytes.data(), payloadSize);
    generator.GetHash(bytes.data() + payloadSize, CnmtReader::kDigestSize);
}

std::vector<uint8_t> makeCnmt(uint64_t titleId = 0x0100ABCD12340000ull) {
    // Minimal Application CNMT with its source-defined 0x10-byte extended header.
    std::vector<uint8_t> bytes(
        CnmtReader::kHeaderSize + CnmtExtendedHeaderReader::kApplicationHeaderSize +
        CnmtReader::kDigestSize, 0);
    put16(bytes, 0x0E,
          static_cast<uint16_t>(CnmtExtendedHeaderReader::kApplicationHeaderSize));
    put64(bytes, 0x20, 0x0100ABCD77770000ull);
    put32(bytes, 0x28, 0x01020304u);
    put32(bytes, 0x2C, 0x05060708u);
    put64(bytes, 0x00, titleId);
    put32(bytes, 0x08, 7);
    bytes[0x0C] = 0x80; // Application content-meta type.
    bytes[0x0D] = 1;    // Platform marker.
    finalizeCnmtDigest(bytes);
    return bytes;
}

bool readPlaintext(void* context, uint64_t offset,
                   uint8_t* destination, size_t size) {
    auto* source = static_cast<ReadOnlyByteSource*>(context);
    return source != nullptr && source->isStable() &&
           source->readAt(offset, destination, size) && source->isStable();
}

NcaSectionIntegrityResult verifiedRange(uint64_t size) {
    NcaSectionIntegrityResult result{};
    result.error = NcaSectionIntegrityError::None;
    result.blocksVerified = 1;
    result.sectionOffsetBytes = 0;
    result.dataOffsetBytes = 0;
    result.dataSizeBytes = size;
    return result;
}

void testExtractsCnmtOnlyFromVerifiedMetaPartitionFs() {
    const auto cnmt = makeCnmt();
    auto pfs0Bytes = makePfs0({
        {"metadata.cnmt", cnmt},
        {"other.bin", std::vector<uint8_t>(0x80, 0xA5)}
    });
    MemorySource ncaEntry(pfs0Bytes);

    std::array<uint8_t, NcaSectionIntegrityVerifier::kFsHeaderSize> fsHeader{};
    fsHeader[2] = NcaMetaNcaReader::kPartitionFsType;
    fsHeader[3] = NcaMetaNcaReader::kHierarchicalSha256HashType;
    fsHeader[4] = NcaMetaNcaReader::kEncryptionNone;

    CnmtSummary summary{};
    std::vector<CnmtContentRecord> contents;
    std::vector<CnmtContentMetaRecord> contentMeta;
    const auto result = NcaMetaNcaReader::extractCnmt(
        NcaMetaNcaReader::kMetaContentType,
        fsHeader.data(), fsHeader.size(), verifiedRange(pfs0Bytes.size()),
        ncaEntry, readPlaintext, &ncaEntry,
        summary, contents, contentMeta);

    assert(result.ok());
    assert(result.cnmtEntryName == "metadata.cnmt");
    assert(result.cnmtEntrySize == cnmt.size());
    assert(summary.titleId == 0x0100ABCD12340000ull);
    assert(summary.version == 7);
    assert(summary.contentCount == 0 && summary.contentMetaCount == 0);
    assert(summary.trailingDigestPresent);
    assert(summary.trailingDigestVerified);
    assert(result.extendedMetadata.recognizedType);
    assert(result.extendedMetadata.extendedHeaderValidated);
    assert(result.extendedMetadata.nestedExtendedDataValidated);
    assert(result.extendedMetadata.patchId == 0x0100ABCD77770000ull);
    assert(contents.empty() && contentMeta.empty());
}

bool readXorDecoded(void* context, uint64_t offset,
                     uint8_t* destination, size_t size) {
    auto* source = static_cast<ReadOnlyByteSource*>(context);
    if (source == nullptr || !source->isStable() ||
        !source->readAt(offset, destination, size)) return false;
    for (size_t i = 0; i < size; ++i) destination[i] ^= 0xA5u;
    return source->isStable();
}

void testAesCtrPartitionFsUsesPlaintextCallback() {
    const auto cnmt = makeCnmt(0x0100ABCD99990000ull);
    const auto plaintextPfs0 = makePfs0({{"meta.cnmt", cnmt}});
    std::vector<uint8_t> encryptedPfs0 = plaintextPfs0;
    for (auto& byte : encryptedPfs0) byte ^= 0xA5u;
    MemorySource ncaEntry(std::move(encryptedPfs0));

    std::array<uint8_t, NcaSectionIntegrityVerifier::kFsHeaderSize> fsHeader{};
    fsHeader[2] = NcaMetaNcaReader::kPartitionFsType;
    fsHeader[3] = NcaMetaNcaReader::kHierarchicalSha256HashType;
    fsHeader[4] = NcaMetaNcaReader::kEncryptionAesCtr;

    CnmtSummary summary{};
    std::vector<CnmtContentRecord> contents;
    std::vector<CnmtContentMetaRecord> contentMeta;
    const auto result = NcaMetaNcaReader::extractCnmt(
        NcaMetaNcaReader::kMetaContentType,
        fsHeader.data(), fsHeader.size(), verifiedRange(plaintextPfs0.size()),
        ncaEntry, readXorDecoded, &ncaEntry,
        summary, contents, contentMeta);
    assert(result.ok());
    assert(result.cnmtEntryName == "meta.cnmt");
    assert(summary.titleId == 0x0100ABCD99990000ull);
}

void testRejectsUnverifiedOrWrongNcaSection() {
    const auto cnmt = makeCnmt();
    const auto pfs0Bytes = makePfs0({{"metadata.cnmt", cnmt}});
    MemorySource ncaEntry(pfs0Bytes);
    std::array<uint8_t, NcaSectionIntegrityVerifier::kFsHeaderSize> fsHeader{};
    fsHeader[2] = NcaMetaNcaReader::kPartitionFsType;
    fsHeader[3] = NcaMetaNcaReader::kHierarchicalSha256HashType;
    fsHeader[4] = NcaMetaNcaReader::kEncryptionNone;

    CnmtSummary summary{};
    std::vector<CnmtContentRecord> contents;
    std::vector<CnmtContentMetaRecord> contentMeta;
    auto unverified = verifiedRange(pfs0Bytes.size());
    unverified.error = NcaSectionIntegrityError::DataHashMismatch;
    assert(NcaMetaNcaReader::extractCnmt(
        NcaMetaNcaReader::kMetaContentType, fsHeader.data(), fsHeader.size(),
        unverified, ncaEntry, readPlaintext, &ncaEntry,
        summary, contents, contentMeta).error ==
        NcaMetaNcaError::SectionIntegrityNotVerified);

    assert(NcaMetaNcaReader::extractCnmt(
        0, fsHeader.data(), fsHeader.size(), verifiedRange(pfs0Bytes.size()),
        ncaEntry, readPlaintext, &ncaEntry,
        summary, contents, contentMeta).error == NcaMetaNcaError::NotMetaNca);

    fsHeader[2] = 0; // RomFS, not PartitionFS.
    assert(NcaMetaNcaReader::extractCnmt(
        NcaMetaNcaReader::kMetaContentType, fsHeader.data(), fsHeader.size(),
        verifiedRange(pfs0Bytes.size()), ncaEntry, readPlaintext, &ncaEntry,
        summary, contents, contentMeta).error ==
        NcaMetaNcaError::UnsupportedFileSystem);

    fsHeader[2] = NcaMetaNcaReader::kPartitionFsType;
    fsHeader[3] = 5; // SHA3 path is not supported in this reader.
    assert(NcaMetaNcaReader::extractCnmt(
        NcaMetaNcaReader::kMetaContentType, fsHeader.data(), fsHeader.size(),
        verifiedRange(pfs0Bytes.size()), ncaEntry, readPlaintext, &ncaEntry,
        summary, contents, contentMeta).error ==
        NcaMetaNcaError::UnsupportedSectionFormat);

    fsHeader[3] = NcaMetaNcaReader::kHierarchicalSha256HashType;
    fsHeader[4] = 4; // AES-CTR-Ex is rejected.
    assert(NcaMetaNcaReader::extractCnmt(
        NcaMetaNcaReader::kMetaContentType, fsHeader.data(), fsHeader.size(),
        verifiedRange(pfs0Bytes.size()), ncaEntry, readPlaintext, &ncaEntry,
        summary, contents, contentMeta).error ==
        NcaMetaNcaError::UnsupportedSectionFormat);
}

void testRejectsCnmtTrailingDigestMismatch() {
    auto cnmt = makeCnmt();
    // Change a record byte without updating the trailing SHA-256.
    cnmt[0x06] ^= 0x01u; // Change the title ID but preserve structural bounds.
    auto independentlyHashedCnmt = cnmt;
    finalizeCnmtDigest(independentlyHashedCnmt);
    std::array<uint8_t, CnmtReader::kDigestSize> expectedCalculatedDigest{};
    std::array<uint8_t, CnmtReader::kDigestSize> expectedStoredDigest{};
    std::copy_n(
        independentlyHashedCnmt.end() - CnmtReader::kDigestSize,
        CnmtReader::kDigestSize, expectedCalculatedDigest.begin());
    std::copy_n(
        cnmt.end() - CnmtReader::kDigestSize,
        CnmtReader::kDigestSize, expectedStoredDigest.begin());
    const auto sectionBytes = makePfs0({{"metadata.cnmt", cnmt}});
    MemorySource ncaEntry(sectionBytes);
    std::array<uint8_t, NcaSectionIntegrityVerifier::kFsHeaderSize> fsHeader{};
    fsHeader[2] = NcaMetaNcaReader::kPartitionFsType;
    fsHeader[3] = NcaMetaNcaReader::kHierarchicalSha256HashType;
    fsHeader[4] = NcaMetaNcaReader::kEncryptionNone;

    CnmtSummary summary{};
    summary.titleId = 0xDEADBEEF;
    std::vector<CnmtContentRecord> contents(1);
    std::vector<CnmtContentMetaRecord> contentMeta(1);
    const auto result = NcaMetaNcaReader::extractCnmt(
        NcaMetaNcaReader::kMetaContentType, fsHeader.data(), fsHeader.size(),
        verifiedRange(sectionBytes.size()), ncaEntry,
        readPlaintext, &ncaEntry, summary, contents, contentMeta);
    assert(result.error == NcaMetaNcaError::CnmtDigestMismatch);
    assert(result.cnmtDigestStatus == CnmtDigestStatus::Mismatch);
    assert(result.cnmtEntryName == "metadata.cnmt");
    assert(result.cnmtEntrySize == cnmt.size());
    assert(result.ncaSectionDataOffsetBytes == 0);
    assert(result.ncaSectionDataSizeBytes == sectionBytes.size());
    assert(result.cnmtHashedPrefixBytes ==
           cnmt.size() - CnmtReader::kDigestSize);
    assert(result.cnmtCalculatedDigest == expectedCalculatedDigest);
    assert(result.cnmtStoredDigest == expectedStoredDigest);
    assert(result.cnmtCalculatedDigest != result.cnmtStoredDigest);
    assert(summary.titleId == 0 && !summary.trailingDigestVerified);
    assert(contents.empty() && contentMeta.empty());
}

void testAcceptsInheritedDevelopmentDigestOnlyForProductionSignedNca() {
    auto cnmt = makeCnmt();
    // A production CNMT can retain the digest calculated for its development
    // counterpart. Mutate a valid header field without rewriting the digest.
    cnmt[0x06] ^= 0x01u;
    const auto sectionBytes = makePfs0({{"metadata.cnmt", cnmt}});
    MemorySource ncaEntry(sectionBytes);
    std::array<uint8_t, NcaSectionIntegrityVerifier::kFsHeaderSize> fsHeader{};
    fsHeader[2] = NcaMetaNcaReader::kPartitionFsType;
    fsHeader[3] = NcaMetaNcaReader::kHierarchicalSha256HashType;
    fsHeader[4] = NcaMetaNcaReader::kEncryptionNone;

    CnmtSummary summary{};
    std::vector<CnmtContentRecord> contents;
    std::vector<CnmtContentMetaRecord> contentMeta;
    const auto result = NcaMetaNcaReader::extractCnmt(
        NcaMetaNcaReader::kMetaContentType, fsHeader.data(), fsHeader.size(),
        verifiedRange(sectionBytes.size()), ncaEntry,
        readPlaintext, &ncaEntry, summary, contents, contentMeta,
        CnmtDigestPolicy::AllowProductionInheritedDevelopmentDigest);

    assert(result.ok());
    assert(result.cnmtDigestStatus ==
           CnmtDigestStatus::InheritedDevelopmentDigest);
    assert(result.cnmtEntryName == "metadata.cnmt");
    assert(result.cnmtEntrySize == cnmt.size());
    assert(result.cnmtHashedPrefixBytes ==
           cnmt.size() - CnmtReader::kDigestSize);
    assert(result.cnmtCalculatedDigest != result.cnmtStoredDigest);
    assert(summary.titleId == 0x0100ABCD12340001ull);
    assert(summary.trailingDigestPresent);
    // The inherited digest is authenticated by the enclosing signed NCA,
    // but it did not match a recomputation over this production CNMT.
    assert(!summary.trailingDigestVerified);
    assert(contents.empty() && contentMeta.empty());
}

void testRejectsInvalidKnownExtendedHeaderBeforePublishingCnmt() {
    auto cnmt = makeCnmt();
    // The packaged header declares an unsupported Application extended-header
    // size; recompute the trailing digest so this reaches the extended parser.
    put16(cnmt, 0x0E, 0x08);
    finalizeCnmtDigest(cnmt);
    const auto sectionBytes = makePfs0({{"metadata.cnmt", cnmt}});
    MemorySource ncaEntry(sectionBytes);
    std::array<uint8_t, NcaSectionIntegrityVerifier::kFsHeaderSize> fsHeader{};
    fsHeader[2] = NcaMetaNcaReader::kPartitionFsType;
    fsHeader[3] = NcaMetaNcaReader::kHierarchicalSha256HashType;
    fsHeader[4] = NcaMetaNcaReader::kEncryptionNone;

    CnmtSummary summary{};
    summary.titleId = 0xDEADBEEF;
    std::vector<CnmtContentRecord> contents(1);
    std::vector<CnmtContentMetaRecord> contentMeta(1);
    const auto result = NcaMetaNcaReader::extractCnmt(
        NcaMetaNcaReader::kMetaContentType, fsHeader.data(), fsHeader.size(),
        verifiedRange(sectionBytes.size()), ncaEntry,
        readPlaintext, &ncaEntry, summary, contents, contentMeta);
    assert(result.error == NcaMetaNcaError::CnmtExtendedMetadataInvalid);
    assert(result.extendedHeaderError ==
           CnmtExtendedHeaderError::ExtendedHeaderSizeMismatch);
    assert(summary.titleId == 0 && contents.empty() && contentMeta.empty());
}

void testRejectsInvalidPatchNestedDataBeforePublishingCnmt() {
    std::vector<uint8_t> cnmt(
        CnmtReader::kHeaderSize + CnmtExtendedHeaderReader::kPatchHeaderSize +
        3 + CnmtReader::kDigestSize, 0);
    put16(cnmt, 0x0E, static_cast<uint16_t>(
        CnmtExtendedHeaderReader::kPatchHeaderSize));
    cnmt[0x0C] = CnmtExtendedHeaderReader::kPatch;
    put64(cnmt, 0x20, 0x0100ABCDAAAA0000ull);
    put32(cnmt, 0x28, 1);
    put32(cnmt, 0x2C, 3);
    cnmt[0x38] = 0x11;
    cnmt[0x39] = 0x22;
    cnmt[0x3A] = 0x33;
    finalizeCnmtDigest(cnmt);

    const auto sectionBytes = makePfs0({{"metadata.cnmt", cnmt}});
    MemorySource ncaEntry(sectionBytes);
    std::array<uint8_t, NcaSectionIntegrityVerifier::kFsHeaderSize> fsHeader{};
    fsHeader[2] = NcaMetaNcaReader::kPartitionFsType;
    fsHeader[3] = NcaMetaNcaReader::kHierarchicalSha256HashType;
    fsHeader[4] = NcaMetaNcaReader::kEncryptionNone;

    CnmtSummary summary{};
    summary.titleId = 0xDEADBEEF;
    std::vector<CnmtContentRecord> contents(1);
    std::vector<CnmtContentMetaRecord> contentMeta(1);
    const auto result = NcaMetaNcaReader::extractCnmt(
        NcaMetaNcaReader::kMetaContentType, fsHeader.data(), fsHeader.size(),
        verifiedRange(sectionBytes.size()), ncaEntry,
        readPlaintext, &ncaEntry, summary, contents, contentMeta);
    assert(result.error == NcaMetaNcaError::CnmtExtendedMetadataInvalid);
    assert(result.extendedHeaderError ==
           CnmtExtendedHeaderError::PatchExtendedDataLayoutOutOfBounds);
    assert(summary.titleId == 0 && contents.empty() && contentMeta.empty());
}

void testRejectsMissingDuplicateAndMalformedCnmtEntries() {
    const auto validCnmt = makeCnmt();
    std::array<uint8_t, NcaSectionIntegrityVerifier::kFsHeaderSize> fsHeader{};
    fsHeader[2] = NcaMetaNcaReader::kPartitionFsType;
    fsHeader[3] = NcaMetaNcaReader::kHierarchicalSha256HashType;
    fsHeader[4] = NcaMetaNcaReader::kEncryptionNone;

    CnmtSummary summary{};
    std::vector<CnmtContentRecord> contents;
    std::vector<CnmtContentMetaRecord> contentMeta;

    auto noCnmtBytes = makePfs0({{"not-meta.bin", std::vector<uint8_t>(32, 0x44)}});
    MemorySource noCnmt(noCnmtBytes);
    assert(NcaMetaNcaReader::extractCnmt(
        NcaMetaNcaReader::kMetaContentType, fsHeader.data(), fsHeader.size(),
        verifiedRange(noCnmtBytes.size()), noCnmt, readPlaintext, &noCnmt,
        summary, contents, contentMeta).error == NcaMetaNcaError::NoCnmtEntry);

    auto duplicateBytes = makePfs0({
        {"one.cnmt", validCnmt}, {"two.cnmt", validCnmt}
    });
    MemorySource duplicate(duplicateBytes);
    assert(NcaMetaNcaReader::extractCnmt(
        NcaMetaNcaReader::kMetaContentType, fsHeader.data(), fsHeader.size(),
        verifiedRange(duplicateBytes.size()), duplicate, readPlaintext, &duplicate,
        summary, contents, contentMeta).error ==
        NcaMetaNcaError::MultipleCnmtEntries);

    const std::vector<uint8_t> malformed(0x20, 0);
    auto malformedBytes = makePfs0({{"broken.cnmt", malformed}});
    MemorySource malformedSource(malformedBytes);
    assert(NcaMetaNcaReader::extractCnmt(
        NcaMetaNcaReader::kMetaContentType, fsHeader.data(), fsHeader.size(),
        verifiedRange(malformedBytes.size()), malformedSource,
        readPlaintext, &malformedSource,
        summary, contents, contentMeta).error == NcaMetaNcaError::CnmtParseFailed);
}

void testVerifiedSectionViewIsBoundedAndRequiresSuccessfulIntegrity() {
    MemorySource source(std::vector<uint8_t>(256, 0x33));
    auto verified = verifiedRange(128);
    verified.dataOffsetBytes = 32;
    NcaVerifiedSectionDataSource view(source, verified, readPlaintext, &source);
    assert(view.isValid() && view.size() == 128);
    std::array<uint8_t, 8> bytes{};
    assert(view.readAt(7, bytes.data(), bytes.size()));
    assert(std::all_of(bytes.begin(), bytes.end(), [](uint8_t b) { return b == 0x33; }));
    assert(!view.readAt(124, bytes.data(), bytes.size()));

    auto failed = verified;
    failed.error = NcaSectionIntegrityError::MasterHashMismatch;
    NcaVerifiedSectionDataSource rejected(source, failed, readPlaintext, &source);
    assert(!rejected.isValid() && rejected.size() == 0);
}

} // namespace

int main() {
    testExtractsCnmtOnlyFromVerifiedMetaPartitionFs();
    testAesCtrPartitionFsUsesPlaintextCallback();
    testRejectsUnverifiedOrWrongNcaSection();
    testRejectsCnmtTrailingDigestMismatch();
    testAcceptsInheritedDevelopmentDigestOnlyForProductionSignedNca();
    testRejectsInvalidKnownExtendedHeaderBeforePublishingCnmt();
    testRejectsInvalidPatchNestedDataBeforePublishingCnmt();
    testRejectsMissingDuplicateAndMalformedCnmtEntries();
    testVerifiedSectionViewIsBoundedAndRequiresSuccessfulIntegrity();
    return 0;
}
