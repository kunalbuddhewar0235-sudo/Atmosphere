#include "switch_cnmt_content_verifier.h"

#include <algorithm>
#include <array>
#include <new>
#include <string>
#include <utility>
#include <vector>

#include <vapours/crypto/crypto_sha256_generator.hpp>

namespace peanuts::content {
namespace {

constexpr char kHexDigits[] = "0123456789abcdef";

bool digestEqual(const uint8_t* lhs, const uint8_t* rhs, size_t size) {
    uint8_t difference = 0;
    for (size_t i = 0; i < size; ++i)
        difference |= static_cast<uint8_t>(lhs[i] ^ rhs[i]);
    return difference == 0;
}

CnmtContentVerificationError mapStreamError(Pfs0Error error) {
    switch (error) {
    case Pfs0Error::None:
        return CnmtContentVerificationError::None;
    case Pfs0Error::SourceChanged:
        return CnmtContentVerificationError::SourceChanged;
    case Pfs0Error::ArchiveChanged:
        return CnmtContentVerificationError::ArchiveChanged;
    case Pfs0Error::EntryNotFound:
        return CnmtContentVerificationError::ContentNotFound;
    case Pfs0Error::InvalidChunkSize:
        return CnmtContentVerificationError::InvalidChunkSize;
    case Pfs0Error::AllocationFailure:
        return CnmtContentVerificationError::AllocationFailure;
    default:
        return CnmtContentVerificationError::StreamFailure;
    }
}

} // namespace

std::string CnmtContentHashVerifier::makeNcaEntryName(
    const std::array<uint8_t, kContentIdBytes>& contentId) {
    std::string name;
    name.reserve(kEntryNameBytes);
    for (const uint8_t value : contentId) {
        name.push_back(kHexDigits[value >> 4u]);
        name.push_back(kHexDigits[value & 0x0Fu]);
    }
    name += ".nca";
    return name;
}

CnmtContentVerificationResult CnmtContentHashVerifier::verifyEntry(
    const ReadOnlyByteSource& ncaEntry,
    const CnmtContentRecord& record,
    size_t chunkBytes,
    ProgressCallback progress,
    void* progressContext) {
    if (record.size == 0 || record.size > 0xFFFFFFFFFFull)
        return {CnmtContentVerificationError::InvalidRecordSize, 0};
    if (chunkBytes == 0 || chunkBytes > kMaximumChunkBytes)
        return {CnmtContentVerificationError::InvalidChunkSize, 0};
    if (!ncaEntry.isStable())
        return {CnmtContentVerificationError::SourceChanged, 0};

    const uint64_t entrySize = ncaEntry.size();
    if (entrySize != record.size)
        return {CnmtContentVerificationError::ContentSizeMismatch, 0};

    try {
        const size_t bufferSize = record.size < static_cast<uint64_t>(chunkBytes)
            ? static_cast<size_t>(record.size) : chunkBytes;
        std::vector<uint8_t> buffer(bufferSize);
        ams::crypto::Sha256Generator generator{};
        generator.Initialize();

        uint64_t bytesHashed = 0;
        while (bytesHashed < record.size) {
            if (!ncaEntry.isStable() || ncaEntry.size() != entrySize)
                return {CnmtContentVerificationError::SourceChanged, bytesHashed};

            const uint64_t remaining = record.size - bytesHashed;
            const size_t request = static_cast<size_t>(
                remaining < static_cast<uint64_t>(buffer.size())
                    ? remaining : static_cast<uint64_t>(buffer.size()));
            if (!ncaEntry.readAt(bytesHashed, buffer.data(), request)) {
                return {(!ncaEntry.isStable() || ncaEntry.size() != entrySize)
                    ? CnmtContentVerificationError::SourceChanged
                    : CnmtContentVerificationError::StreamFailure,
                    bytesHashed};
            }
            if (!ncaEntry.isStable() || ncaEntry.size() != entrySize)
                return {CnmtContentVerificationError::SourceChanged, bytesHashed};

            generator.Update(buffer.data(), request);
            bytesHashed += static_cast<uint64_t>(request);
            if (progress != nullptr && !progress(progressContext, bytesHashed))
                return {CnmtContentVerificationError::Cancelled, bytesHashed};
        }

        if (!ncaEntry.isStable() || ncaEntry.size() != entrySize)
            return {CnmtContentVerificationError::SourceChanged, bytesHashed};

        std::array<uint8_t, kDigestBytes> calculated{};
        generator.GetHash(calculated.data(), calculated.size());
        if (!digestEqual(calculated.data(), record.hash.data(), calculated.size()))
            return {CnmtContentVerificationError::DigestMismatch, bytesHashed};

        return {CnmtContentVerificationError::None, bytesHashed};
    } catch (const std::bad_alloc&) {
        return {CnmtContentVerificationError::AllocationFailure, 0};
    }
}

CnmtContentVerificationResult CnmtContentHashVerifier::verifyRecord(
    const Pfs0Archive& archive,
    const ReadOnlyByteSource& packageSource,
    const CnmtContentRecord& record,
    size_t chunkBytes) {
    if (record.size == 0 || record.size > 0xFFFFFFFFFFull)
        return {CnmtContentVerificationError::InvalidRecordSize, 0};
    if (!archive.isSource(packageSource))
        return {CnmtContentVerificationError::WrongArchiveSource, 0};
    if (!packageSource.isStable() ||
        packageSource.size() != archive.parsedSourceSize()) {
        return {CnmtContentVerificationError::SourceChanged, 0};
    }
    if (chunkBytes == 0 || chunkBytes > Pfs0Archive::kMaximumChunkBytes)
        return {CnmtContentVerificationError::InvalidChunkSize, 0};

    try {
        const std::string entryName = makeNcaEntryName(record.contentId);
        const Pfs0Entry* const entry = archive.findEntry(entryName);
        if (entry == nullptr)
            return {CnmtContentVerificationError::ContentNotFound, 0};
        if (entry->size != record.size)
            return {CnmtContentVerificationError::ContentSizeMismatch, 0};

        ams::crypto::Sha256Generator generator{};
        generator.Initialize();
        uint64_t bytesHashed = 0;
        bool streamOffsetMismatch = false;

        const Pfs0Error streamResult = archive.forEachEntryChunk(
            packageSource, entryName,
            [&generator, &bytesHashed, &streamOffsetMismatch, expectedSize = record.size](
                const uint8_t* bytes, size_t size, uint64_t entryOffset) {
                if (bytes == nullptr || entryOffset != bytesHashed ||
                    bytesHashed > expectedSize ||
                    static_cast<uint64_t>(size) > expectedSize - bytesHashed) {
                    streamOffsetMismatch = true;
                    return false;
                }
                generator.Update(bytes, size);
                bytesHashed += static_cast<uint64_t>(size);
                return true;
            },
            chunkBytes);

        if (!packageSource.isStable() ||
            packageSource.size() != archive.parsedSourceSize()) {
            return {CnmtContentVerificationError::SourceChanged, bytesHashed};
        }
        if (streamResult == Pfs0Error::VisitorRejected && streamOffsetMismatch)
            return {CnmtContentVerificationError::StreamOffsetMismatch, bytesHashed};
        if (streamResult != Pfs0Error::None)
            return {mapStreamError(streamResult), bytesHashed};
        if (bytesHashed != record.size)
            return {CnmtContentVerificationError::StreamFailure, bytesHashed};

        std::array<uint8_t, kDigestBytes> calculated{};
        generator.GetHash(calculated.data(), calculated.size());
        if (!digestEqual(calculated.data(), record.hash.data(),
                         calculated.size())) {
            return {CnmtContentVerificationError::DigestMismatch, bytesHashed};
        }

        return {CnmtContentVerificationError::None, bytesHashed};
    } catch (const std::bad_alloc&) {
        return {CnmtContentVerificationError::AllocationFailure, 0};
    }
}

} // namespace peanuts::content
