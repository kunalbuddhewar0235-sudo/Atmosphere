#pragma once

#include "switch_cnmt_reader.h"
#include "switch_pfs0_reader.h"

#include <array>
#include <cstddef>
#include <cstdint>
#include <string>

namespace peanuts::content {

enum class CnmtContentVerificationError : uint8_t {
    None,
    InvalidRecordSize,
    WrongArchiveSource,
    ArchiveChanged,
    SourceChanged,
    ContentNotFound,
    ContentSizeMismatch,
    InvalidChunkSize,
    StreamOffsetMismatch,
    StreamFailure,
    DigestMismatch,
    AllocationFailure,
    Cancelled,
};

struct CnmtContentVerificationResult {
    CnmtContentVerificationError error = CnmtContentVerificationError::None;
    uint64_t bytesHashed = 0;

    bool ok() const { return error == CnmtContentVerificationError::None; }
};

// Verifies one CNMT PackagedContentInfo record against the matching PFS0 NCA
// entry. The expected digest covers the complete NCA entry as stored in NSP,
// not a decrypted NCA section. Content IDs are rendered as their 16 raw bytes
// in lowercase hexadecimal followed by ".nca", matching Atmosphere's NCM
// content-name convention.
//
// The verifier streams through Pfs0Archive's bounded chunk API and never
// materializes a complete NCA in memory. The trailing digest on the CNMT file
// itself is a separate field and is not verified by this API.
class CnmtContentHashVerifier {
public:
    using ProgressCallback = bool (*)(void* context, uint64_t bytesHashed);
    static constexpr size_t kContentIdBytes = 16;
    static constexpr size_t kDigestBytes = 32;
    static constexpr size_t kEntryNameBytes = kContentIdBytes * 2 + 4;
    static constexpr size_t kDefaultChunkBytes = Pfs0Archive::kDefaultChunkBytes;
    static constexpr size_t kMaximumChunkBytes = Pfs0Archive::kMaximumChunkBytes;

    static std::string makeNcaEntryName(
        const std::array<uint8_t, kContentIdBytes>& contentId);

    // Verifies an already-resolved NCA entry view. Any container whose
    // entry view implements ReadOnlyByteSource (PFS0 or HFS0) can use this
    // path. The method reads only bounded chunks and never materializes the
    // full NCA payload.
    static CnmtContentVerificationResult verifyEntry(
        const ReadOnlyByteSource& ncaEntry,
        const CnmtContentRecord& record,
        size_t chunkBytes = kDefaultChunkBytes,
        ProgressCallback progress = nullptr,
        void* progressContext = nullptr);

    static CnmtContentVerificationResult verifyRecord(
        const Pfs0Archive& archive,
        const ReadOnlyByteSource& packageSource,
        const CnmtContentRecord& record,
        size_t chunkBytes = Pfs0Archive::kDefaultChunkBytes);
};

} // namespace peanuts::content
