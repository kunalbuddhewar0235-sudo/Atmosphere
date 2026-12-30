#include "switch_nca_meta_reader.h"
#include "switch_cnmt_digest_verifier.h"

#include <algorithm>
#include <new>
#include <utility>

namespace peanuts::content {
namespace {

bool hasCnmtSuffix(const std::string& name) {
    constexpr char kSuffix[] = ".cnmt";
    constexpr size_t kSuffixLength = sizeof(kSuffix) - 1u;
    return name.size() >= kSuffixLength &&
           name.compare(name.size() - kSuffixLength, kSuffixLength, kSuffix) == 0;
}

} // namespace

NcaVerifiedSectionDataSource::NcaVerifiedSectionDataSource(
    const ReadOnlyByteSource& ncaEntry,
    const NcaSectionIntegrityResult& verifiedIntegrity,
    NcaSectionReadAt plaintextReadAt,
    void* readContext) {
    if (!verifiedIntegrity.ok() || plaintextReadAt == nullptr ||
        !ncaEntry.isStable()) {
        return;
    }

    const uint64_t sourceSize = ncaEntry.size();
    if (verifiedIntegrity.dataOffsetBytes > sourceSize ||
        verifiedIntegrity.dataSizeBytes == 0 ||
        verifiedIntegrity.dataSizeBytes >
            sourceSize - verifiedIntegrity.dataOffsetBytes) {
        return;
    }

    ncaEntry_ = &ncaEntry;
    plaintextReadAt_ = plaintextReadAt;
    readContext_ = readContext;
    sourceSize_ = sourceSize;
    dataOffset_ = verifiedIntegrity.dataOffsetBytes;
    dataSize_ = verifiedIntegrity.dataSizeBytes;
}

bool NcaVerifiedSectionDataSource::isValid() const {
    return ncaEntry_ != nullptr && plaintextReadAt_ != nullptr &&
           ncaEntry_->isStable() && ncaEntry_->size() == sourceSize_ &&
           dataOffset_ <= sourceSize_ &&
           dataSize_ <= sourceSize_ - dataOffset_;
}

bool NcaVerifiedSectionDataSource::isStable() const {
    return isValid();
}

uint64_t NcaVerifiedSectionDataSource::size() const {
    return isValid() ? dataSize_ : 0;
}

bool NcaVerifiedSectionDataSource::readAt(
    uint64_t offset, uint8_t* destination, size_t size) const {
    if (!isValid() || (size != 0 && destination == nullptr))
        return false;
    const uint64_t requested = static_cast<uint64_t>(size);
    if (offset > dataSize_ || requested > dataSize_ - offset)
        return false;
    if (size == 0) return true;

    if (offset > UINT64_MAX - dataOffset_)
        return false;
    const uint64_t absoluteOffset = dataOffset_ + offset;
    if (!plaintextReadAt_(readContext_, absoluteOffset, destination, size))
        return false;
    return isStable();
}

NcaMetaNcaResult NcaMetaNcaReader::extractCnmt(
    uint8_t ncaContentType,
    const uint8_t* fsHeader, size_t fsHeaderSize,
    const NcaSectionIntegrityResult& verifiedIntegrity,
    const ReadOnlyByteSource& ncaEntry,
    NcaSectionReadAt plaintextReadAt, void* readContext,
    CnmtSummary& summary,
    std::vector<CnmtContentRecord>& contents,
    std::vector<CnmtContentMetaRecord>& contentMeta,
    CnmtDigestPolicy digestPolicy) {
    summary = {};
    contents.clear();
    contentMeta.clear();

    if (fsHeader == nullptr || plaintextReadAt == nullptr)
        return {NcaMetaNcaError::InvalidInput};
    if (ncaContentType != kMetaContentType)
        return {NcaMetaNcaError::NotMetaNca};
    if (fsHeaderSize < NcaSectionIntegrityVerifier::kFsHeaderSize)
        return {NcaMetaNcaError::InvalidInput};
    if (!verifiedIntegrity.ok() || verifiedIntegrity.blocksVerified == 0)
        return {NcaMetaNcaError::SectionIntegrityNotVerified};
    if (fsHeader[2] != kPartitionFsType)
        return {NcaMetaNcaError::UnsupportedFileSystem};
    if (fsHeader[3] != kHierarchicalSha256HashType)
        return {NcaMetaNcaError::UnsupportedSectionFormat};
    if (fsHeader[4] != kEncryptionNone &&
        fsHeader[4] != kEncryptionAesCtr)
        return {NcaMetaNcaError::UnsupportedSectionFormat};
    if (!ncaEntry.isStable())
        return {NcaMetaNcaError::SourceChanged};

    NcaVerifiedSectionDataSource sectionData(
        ncaEntry, verifiedIntegrity, plaintextReadAt, readContext);
    if (!sectionData.isValid())
        return {NcaMetaNcaError::InvalidVerifiedRange};

    NcaMetaNcaResult result{};
    result.ncaSectionDataOffsetBytes = verifiedIntegrity.dataOffsetBytes;
    result.ncaSectionDataSizeBytes = verifiedIntegrity.dataSizeBytes;

    Pfs0Archive archive;
    const auto parsedArchive = archive.parse(sectionData);
    if (!parsedArchive.ok()) {
        result.error = parsedArchive.error == Pfs0Error::SourceChanged
            ? NcaMetaNcaError::SourceChanged
            : NcaMetaNcaError::PartitionFsParseFailed;
        result.pfs0Error = parsedArchive.error;
        return result;
    }
    result.pfs0DataRegionOffsetBytes = archive.dataRegionOffset();

    const Pfs0Entry* cnmtEntry = nullptr;
    for (const auto& entry : archive.entries()) {
        if (!hasCnmtSuffix(entry.name) || entry.size == 0) continue;
        if (cnmtEntry != nullptr) {
            result.error = NcaMetaNcaError::MultipleCnmtEntries;
            return result;
        }
        cnmtEntry = &entry;
    }
    if (cnmtEntry == nullptr) {
        result.error = NcaMetaNcaError::NoCnmtEntry;
        return result;
    }

    // Preserve the exact inner-PFS0 location before subsequent parsing or
    // digest verification can fail. The caller receives offsets, not content.
    result.cnmtEntryName = cnmtEntry->name;
    result.cnmtEntrySize = cnmtEntry->size;
    result.cnmtEntryOffsetBytes = cnmtEntry->offset;

    if (cnmtEntry->size > kMaximumCnmtBytes ||
        cnmtEntry->size > static_cast<uint64_t>(static_cast<size_t>(-1))) {
        result.error = NcaMetaNcaError::CnmtTooLarge;
        return result;
    }

    std::vector<uint8_t> cnmtBytes;
    const Pfs0Error readError = archive.readEntry(
        sectionData, cnmtEntry->name, cnmtBytes, kMaximumCnmtBytes);
    if (readError != Pfs0Error::None) {
        result.pfs0Error = readError;
        if (readError == Pfs0Error::SourceChanged)
            result.error = NcaMetaNcaError::SourceChanged;
        else if (readError == Pfs0Error::FileTooLarge)
            result.error = NcaMetaNcaError::CnmtTooLarge;
        else
            result.error = NcaMetaNcaError::CnmtReadFailed;
        return result;
    }

    CnmtSummary parsedSummary{};
    std::vector<CnmtContentRecord> parsedContents;
    std::vector<CnmtContentMetaRecord> parsedMeta;
    const auto parsedCnmt = CnmtReader::parse(
        cnmtBytes.data(), cnmtBytes.size(),
        parsedSummary, parsedContents, parsedMeta);
    if (!parsedCnmt.ok()) {
        result.error = NcaMetaNcaError::CnmtParseFailed;
        result.cnmtError = parsedCnmt.error;
        return result;
    }

    const auto digestResult = CnmtDigestVerifier::verify(
        cnmtBytes.data(), cnmtBytes.size());
    result.cnmtHashedPrefixBytes = digestResult.hashedBytes;
    result.cnmtCalculatedDigest = digestResult.calculatedDigest;
    result.cnmtStoredDigest = digestResult.storedDigest;
    if (digestResult.ok()) {
        result.cnmtDigestStatus = CnmtDigestStatus::Verified;
        parsedSummary.trailingDigestVerified = true;
    } else if (digestResult.error == CnmtDigestError::DigestMismatch) {
        if (digestPolicy ==
            CnmtDigestPolicy::AllowProductionInheritedDevelopmentDigest) {
            // Switch production CNMT retains the digest from its development
            // counterpart. The enclosing production NCA Sign1 and verified
            // HierarchicalSha256 section authenticate these exact CNMT bytes.
            // Keep trailingDigestVerified false: no local digest match occurred.
            result.cnmtDigestStatus =
                CnmtDigestStatus::InheritedDevelopmentDigest;
        } else {
            result.cnmtDigestStatus = CnmtDigestStatus::Mismatch;
            result.error = NcaMetaNcaError::CnmtDigestMismatch;
            return result;
        }
    } else {
        result.cnmtDigestStatus = CnmtDigestStatus::Invalid;
        result.error = NcaMetaNcaError::CnmtDigestInvalid;
        return result;
    }

    CnmtExtendedMetadataSummary parsedExtendedMetadata{};
    const auto extendedHeaderResult = CnmtExtendedHeaderReader::parse(
        cnmtBytes.data(), cnmtBytes.size(), parsedSummary,
        parsedExtendedMetadata);
    if (!extendedHeaderResult.ok()) {
        result.error = NcaMetaNcaError::CnmtExtendedMetadataInvalid;
        result.extendedHeaderError = extendedHeaderResult.error;
        return result;
    }

    if (!sectionData.isStable() || !ncaEntry.isStable()) {
        result.error = NcaMetaNcaError::SourceChanged;
        return result;
    }

    result.extendedMetadata = parsedExtendedMetadata;
    summary = parsedSummary;
    contents.swap(parsedContents);
    contentMeta.swap(parsedMeta);
    return result;
}

} // namespace peanuts::content
