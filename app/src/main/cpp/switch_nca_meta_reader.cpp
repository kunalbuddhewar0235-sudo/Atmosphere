#include "switch_nca_meta_reader.h"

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
    std::vector<CnmtContentMetaRecord>& contentMeta) {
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

    Pfs0Archive archive;
    const auto parsedArchive = archive.parse(sectionData);
    if (!parsedArchive.ok()) {
        return {parsedArchive.error == Pfs0Error::SourceChanged
            ? NcaMetaNcaError::SourceChanged
            : NcaMetaNcaError::PartitionFsParseFailed,
            parsedArchive.error};
    }

    const Pfs0Entry* cnmtEntry = nullptr;
    for (const auto& entry : archive.entries()) {
        if (!hasCnmtSuffix(entry.name) || entry.size == 0) continue;
        if (cnmtEntry != nullptr)
            return {NcaMetaNcaError::MultipleCnmtEntries};
        cnmtEntry = &entry;
    }
    if (cnmtEntry == nullptr)
        return {NcaMetaNcaError::NoCnmtEntry};
    if (cnmtEntry->size > kMaximumCnmtBytes ||
        cnmtEntry->size > static_cast<uint64_t>(static_cast<size_t>(-1))) {
        return {NcaMetaNcaError::CnmtTooLarge};
    }

    std::vector<uint8_t> cnmtBytes;
    const Pfs0Error readError = archive.readEntry(
        sectionData, cnmtEntry->name, cnmtBytes, kMaximumCnmtBytes);
    if (readError != Pfs0Error::None) {
        if (readError == Pfs0Error::SourceChanged)
            return {NcaMetaNcaError::SourceChanged, readError};
        if (readError == Pfs0Error::FileTooLarge)
            return {NcaMetaNcaError::CnmtTooLarge, readError};
        return {NcaMetaNcaError::CnmtReadFailed, readError};
    }

    CnmtSummary parsedSummary{};
    std::vector<CnmtContentRecord> parsedContents;
    std::vector<CnmtContentMetaRecord> parsedMeta;
    const auto parsedCnmt = CnmtReader::parse(
        cnmtBytes.data(), cnmtBytes.size(),
        parsedSummary, parsedContents, parsedMeta);
    if (!parsedCnmt.ok())
        return {NcaMetaNcaError::CnmtParseFailed,
                Pfs0Error::None, parsedCnmt.error};

    // Retail CNMT files carry the digest generated for their development
    // counterpart. The retail bytes are therefore not a valid input to a
    // self-hash comparison. At this call site the containing NCA has already
    // passed production Sign1 and its section HierarchicalSha256 verification;
    // preserve the embedded digest as present, but do not claim it was
    // independently verified. Referenced NCA hashes are checked separately.
    CnmtExtendedMetadataSummary parsedExtendedMetadata{};
    const auto extendedHeaderResult = CnmtExtendedHeaderReader::parse(
        cnmtBytes.data(), cnmtBytes.size(), parsedSummary,
        parsedExtendedMetadata);
    if (!extendedHeaderResult.ok()) {
        return {NcaMetaNcaError::CnmtExtendedMetadataInvalid,
                Pfs0Error::None, CnmtError::None, extendedHeaderResult.error};
    }

    if (!sectionData.isStable() || !ncaEntry.isStable())
        return {NcaMetaNcaError::SourceChanged};

    NcaMetaNcaResult result{};
    result.cnmtEntryName = cnmtEntry->name;
    result.cnmtEntrySize = cnmtEntry->size;
    result.extendedMetadata = parsedExtendedMetadata;
    summary = parsedSummary;
    contents.swap(parsedContents);
    contentMeta.swap(parsedMeta);
    return result;
}

} // namespace peanuts::content
