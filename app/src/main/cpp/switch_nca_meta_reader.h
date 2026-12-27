#pragma once

#include "switch_cnmt_reader.h"
#include "switch_cnmt_extended_header.h"
#include "switch_nca_main_header.h"
#include "switch_nca_section_integrity.h"
#include "switch_pfs0_reader.h"

#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace peanuts::content {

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
// Meta NCA PartitionFS section. The caller must require production NCA Sign1
// before invoking this reader, and the section must already pass its NCA
// HierarchicalSha256 tree. Retail CNMT's embedded digest is retained as an
// opaque development-counterpart digest; it is not recomputed over retail
// bytes. Referenced-content NCA hashes are verified by the package verifier.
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
        std::vector<CnmtContentMetaRecord>& contentMeta);
};

} // namespace peanuts::content
