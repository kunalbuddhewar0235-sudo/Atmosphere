#pragma once

#include "switch_cnmt_reader.h"
#include "switch_cnmt_extended_header.h"
#include "switch_nca_main_header.h"
#include "switch_nca_section_integrity.h"
#include "switch_pfs0_reader.h"

#include <array>
#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace peanuts::content {

enum class CnmtDigestPolicy : uint8_t {
    // Require a byte-for-byte SHA-256 match. Use for development CNMT inputs.
    RequireMatch,
    // Production-signed NCA sections may contain the digest inherited from
    // their development CNMT counterpart. The mismatch is reported, not hidden.
    AllowProductionInheritedDevelopmentDigest,
};

enum class CnmtDigestStatus : uint8_t {
    NotChecked,
    Verified,
    Mismatch,
    InheritedDevelopmentDigest,
    Invalid,
};

enum class NcaMetaNcaError : uint8_t {
    None,
    InvalidInput,
    NotMetaNca,
    HeaderSignatureUnverified,
    SectionIntegrityNotVerified,
    UnsupportedFileSystem,
    UnsupportedSectionFormat,
    SourceChanged,
    InvalidVerifiedRange,
    PartitionFsParseFailed,
    NoCnmtEntry,
    MultipleCnmtEntries,
    CnmtTooLarge,
    CnmtReadFailed,
    CnmtParseFailed,
    CnmtDigestMismatch,
    CnmtDigestInvalid,
    CnmtExtendedMetadataInvalid,
};

struct NcaMetaNcaResult {
    NcaMetaNcaError error = NcaMetaNcaError::None;
    Pfs0Error pfs0Error = Pfs0Error::None;
    CnmtError cnmtError = CnmtError::None;
    CnmtExtendedHeaderError extendedHeaderError = CnmtExtendedHeaderError::None;
    CnmtExtendedMetadataSummary extendedMetadata{};
    std::string cnmtEntryName;
    uint64_t cnmtEntrySize = 0;
    uint64_t ncaSectionDataOffsetBytes = 0;
    uint64_t ncaSectionDataSizeBytes = 0;
    uint64_t pfs0DataRegionOffsetBytes = 0;
    uint64_t cnmtEntryOffsetBytes = 0;
    size_t cnmtHashedPrefixBytes = 0;
    std::array<uint8_t, CnmtReader::kDigestSize> cnmtCalculatedDigest{};
    std::array<uint8_t, CnmtReader::kDigestSize> cnmtStoredDigest{};
    CnmtDigestStatus cnmtDigestStatus = CnmtDigestStatus::NotChecked;

    NcaMetaNcaResult() = default;
    NcaMetaNcaResult(
        NcaMetaNcaError resultError,
        Pfs0Error archiveError = Pfs0Error::None,
        CnmtError parseError = CnmtError::None,
        CnmtExtendedHeaderError extendedError = CnmtExtendedHeaderError::None)
        : error(resultError),
          pfs0Error(archiveError),
          cnmtError(parseError),
          extendedHeaderError(extendedError) {}

    bool ok() const { return error == NcaMetaNcaError::None; }
};

// A bounded view of the plaintext data region from a section that has already
// passed NcaSectionIntegrityVerifier. The read callback must return plaintext
// at absolute NCA-entry offsets (raw storage for None, decrypting storage for
// AES-CTR). The callback context and backing source must outlive this view.
class NcaVerifiedSectionDataSource final : public ReadOnlyByteSource {
public:
    NcaVerifiedSectionDataSource(
        const ReadOnlyByteSource& ncaEntry,
        const NcaSectionIntegrityResult& verifiedIntegrity,
        NcaSectionReadAt plaintextReadAt,
        void* readContext);

    bool isValid() const;
    uint64_t size() const override;
    bool readAt(uint64_t offset, uint8_t* destination, size_t size) const override;
    bool isStable() const override;

private:
    const ReadOnlyByteSource* ncaEntry_ = nullptr;
    NcaSectionReadAt plaintextReadAt_ = nullptr;
    void* readContext_ = nullptr;
    uint64_t sourceSize_ = 0;
    uint64_t dataOffset_ = 0;
    uint64_t dataSize_ = 0;
};

// Extracts and structurally parses the single .cnmt file from a verified
// Meta NCA PartitionFS section. Digest policy is explicit: strict mode requires
// a local trailing SHA-256 match; production mode reports a mismatch as the
// inherited development digest, relying on production NCA Sign1 and verified
// section integrity for byte authenticity. Structural and extended metadata
// validation remain mandatory in both modes.
class NcaMetaNcaReader {
public:
    static constexpr uint8_t kMetaContentType = 1;
    static constexpr uint8_t kPartitionFsType = 1;
    static constexpr uint8_t kHierarchicalSha256HashType = 2;
    static constexpr uint8_t kEncryptionNone = 1;
    static constexpr uint8_t kEncryptionAesCtr = 3;
    static constexpr size_t kMaximumCnmtBytes = CnmtReader::kMaximumFileSize;

    static NcaMetaNcaResult extractCnmt(
        uint8_t ncaContentType,
        const uint8_t* fsHeader, size_t fsHeaderSize,
        const NcaSectionIntegrityResult& verifiedIntegrity,
        const ReadOnlyByteSource& ncaEntry,
        NcaSectionReadAt plaintextReadAt, void* readContext,
        CnmtSummary& summary,
        std::vector<CnmtContentRecord>& contents,
        std::vector<CnmtContentMetaRecord>& contentMeta,
        CnmtDigestPolicy digestPolicy = CnmtDigestPolicy::RequireMatch);
};

} // namespace peanuts::content
