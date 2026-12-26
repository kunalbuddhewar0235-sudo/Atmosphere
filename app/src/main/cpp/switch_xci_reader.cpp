#include "switch_xci_reader.h"

#include <algorithm>
#include <array>
#include <cstring>
#include <new>

#include <vapours/crypto/crypto_sha256_generator.hpp>

namespace peanuts::content {
namespace {
uint32_t readU32(const uint8_t* p) {
    return static_cast<uint32_t>(p[0]) |
           (static_cast<uint32_t>(p[1]) << 8u) |
           (static_cast<uint32_t>(p[2]) << 16u) |
           (static_cast<uint32_t>(p[3]) << 24u);
}
uint64_t readU64(const uint8_t* p) {
    return static_cast<uint64_t>(readU32(p)) |
           (static_cast<uint64_t>(readU32(p + 4)) << 32u);
}
bool equalDigest(const uint8_t* a, const uint8_t* b, size_t size) {
    uint8_t difference = 0;
    for (size_t i = 0; i < size; ++i)
        difference |= static_cast<uint8_t>(a[i] ^ b[i]);
    return difference == 0;
}
std::string toHex(const uint8_t* bytes, size_t size) {
    static constexpr char hex[] = "0123456789abcdef";
    std::string out;
    out.reserve(size * 2u);
    for (size_t i = 0; i < size; ++i) {
        out.push_back(hex[(bytes[i] >> 4u) & 0x0Fu]);
        out.push_back(hex[bytes[i] & 0x0Fu]);
    }
    return out;
}
bool verifyPrefixHash(const ReadOnlyByteSource& source, uint64_t size,
                      const uint8_t* expected, size_t chunkBytes) {
    if (size > source.size() || !source.isStable() || chunkBytes == 0) return false;
    ams::crypto::Sha256Generator generator{};
    generator.Initialize();
    std::vector<uint8_t> buffer(chunkBytes);
    uint64_t offset = 0;
    while (offset < size) {
        const size_t amount = static_cast<size_t>(
            std::min<uint64_t>(size - offset, buffer.size()));
        if (!source.readAt(offset, buffer.data(), amount)) return false;
        if (!source.isStable()) return false;
        generator.Update(buffer.data(), amount);
        offset += amount;
    }
    std::array<uint8_t, 32> calculated{};
    generator.GetHash(calculated.data(), calculated.size());
    return source.isStable() && equalDigest(calculated.data(), expected, calculated.size());
}
bool validRootPartitionName(const std::string& name) {
    return name == "normal" || name == "logo" ||
           name == "update" || name == "secure";
}
} // namespace

void XciReader::SliceSource::bind(
    const ReadOnlyByteSource& parent, uint64_t offset, uint64_t size) {
    parent_ = &parent;
    parentSize_ = parent.size();
    offset_ = offset;
    size_ = size;
    if (offset > parentSize_ || size > parentSize_ - offset) {
        parent_ = nullptr;
        parentSize_ = offset_ = size_ = 0;
    }
}

uint64_t XciReader::SliceSource::size() const {
    return isStable() ? size_ : 0;
}

bool XciReader::SliceSource::isStable() const {
    return parent_ != nullptr && parent_->isStable() &&
           parent_->size() == parentSize_ &&
           offset_ <= parentSize_ && size_ <= parentSize_ - offset_;
}

bool XciReader::SliceSource::readAt(
    uint64_t offset, uint8_t* destination, size_t size) const {
    if (!isStable() || (size != 0 && destination == nullptr)) return false;
    const uint64_t requested = static_cast<uint64_t>(size);
    if (offset > size_ || requested > size_ - offset) return false;
    if (size == 0) return true;
    if (!parent_->readAt(offset_ + offset, destination, size)) return false;
    return isStable();
}

XciInspectionResult XciReader::parse(const ReadOnlyByteSource& source) {
    secureSource_.reset();
    rootArchive_ = Hfs0Archive{};
    secureArchive_ = Hfs0Archive{};
    rootHfs0Offset_ = 0;
    rootHeaderSize_ = 0;
    packageIdHex_.clear();

    if (!source.isStable()) return {XciError::SourceChanged};
    if (source.size() < kCardHeaderBytes)
        return {XciError::HeaderTooSmall};

    std::array<uint8_t, kCardHeaderBytes> cardHeader{};
    bool isTrimmed = false;
    if (source.size() >= kCardHeaderOffset + kCardHeaderBytes) {
        if (!source.readAt(kCardHeaderOffset, cardHeader.data(), cardHeader.size()))
            return {(!source.isStable() ? XciError::SourceChanged
                                        : XciError::CardHeaderReadFailed)};
    }
    if (!source.isStable()) return {XciError::SourceChanged};
    if (source.size() < kCardHeaderOffset + kCardHeaderBytes ||
        cardHeader[0x100] != 'H' || cardHeader[0x101] != 'E' ||
        cardHeader[0x102] != 'A' || cardHeader[0x103] != 'D') {
        if (!source.readAt(0u, cardHeader.data(), cardHeader.size()))
            return {(!source.isStable() ? XciError::SourceChanged
                                        : XciError::CardHeaderReadFailed)};
        if (!source.isStable()) return {XciError::SourceChanged};
        if (cardHeader[0x100] != 'H' || cardHeader[0x101] != 'E' ||
            cardHeader[0x102] != 'A' || cardHeader[0x103] != 'D') {
            return {XciError::InvalidCardHeaderMagic};
        }
        isTrimmed = true;
    }

    // Retail CardHeader.partition_fs_header_address (0x130) is stored in bytes
    // (commonly 0xF000 relative to CardHeader, placing root HFS0 at 0x10000 in
    // untrimmed dumps and 0xF000 in trimmed dumps, or 0x10000 as a file offset).
    // Also accept 0x200-byte page units used by earlier synthetic fixtures.
    constexpr uint64_t kGamecardPageBytes = 0x200;
    constexpr uint64_t kTrimmedRootHfs0Offset = 0xF000;
    const uint64_t rawRootAddress = readU64(cardHeader.data() + 0x130);
    const uint64_t headerSize = readU64(cardHeader.data() + 0x138);
    if (headerSize == 0 || headerSize > kMaximumRootHeaderBytes)
        return {XciError::InvalidPartitionHeaderSize};
    const uint64_t sourceSize = source.size();
    const uint64_t headerEnd = isTrimmed ? kCardHeaderBytes : (kCardHeaderOffset + kCardHeaderBytes);
    const uint64_t keyAreaBias = isTrimmed ? 0u : kCardHeaderOffset;
    uint64_t candidates[5]{};
    size_t candidateCount = 0;
    auto pushCandidate = [&](uint64_t offset) {
        for (size_t i = 0; i < candidateCount; ++i) {
            if (candidates[i] == offset) return;
        }
        if (candidateCount < 5) candidates[candidateCount++] = offset;
    };
    if (rawRootAddress <= UINT64_MAX - keyAreaBias)
        pushCandidate(keyAreaBias + rawRootAddress);
    pushCandidate(rawRootAddress);
    if (isTrimmed && rawRootAddress >= kCardHeaderOffset)
        pushCandidate(rawRootAddress - kCardHeaderOffset);
    if (rawRootAddress <= UINT64_MAX / kGamecardPageBytes) {
        const uint64_t pageBytes = rawRootAddress * kGamecardPageBytes;
        pushCandidate(pageBytes);
        if (isTrimmed && pageBytes >= kCardHeaderOffset)
            pushCandidate(pageBytes - kCardHeaderOffset);
    }
    uint64_t rootOffset = 0;
    bool foundRoot = false;
    for (size_t i = 0; i < candidateCount; ++i) {
        const uint64_t candidate = candidates[i];
        if (candidate < headerEnd || (candidate % kGamecardPageBytes) != 0 ||
            candidate > sourceSize || headerSize > sourceSize - candidate) {
            continue;
        }
        std::array<uint8_t, 4> magic{};
        if (source.readAt(candidate, magic.data(), magic.size()) &&
            magic[0] == 'H' && magic[1] == 'F' && magic[2] == 'S' && magic[3] == '0') {
            rootOffset = candidate;
            foundRoot = true;
            break;
        }
    }
    if (!foundRoot) {
        if (rawRootAddress == kExpectedRootHfs0Offset / kGamecardPageBytes ||
            rawRootAddress == kTrimmedRootHfs0Offset ||
            rawRootAddress == kExpectedRootHfs0Offset) {
            const uint64_t fallback = isTrimmed ? kTrimmedRootHfs0Offset : kExpectedRootHfs0Offset;
            if (fallback > sourceSize || headerSize > sourceSize - fallback)
                return {XciError::PartitionHeaderOutOfBounds};
        }
        return {XciError::UnsupportedPartitionOffset};
    }

    rootSource_.bind(source, rootOffset, sourceSize - rootOffset);
    const auto parsed = rootArchive_.parse(rootSource_);
    if (!parsed.ok()) {
        XciInspectionResult out{};
        out.error = XciError::RootHfs0ParseFailed;
        return out;
    }
    if (rootArchive_.dataRegionOffset() != headerSize)
        return {XciError::RootHeaderSizeMismatch};
    if (!verifyPrefixHash(rootSource_, headerSize,
                          cardHeader.data() + 0x140, 256u * 1024u)) {
        return {(!source.isStable() || !rootSource_.isStable())
            ? XciError::SourceChanged : XciError::RootHeaderHashMismatch};
    }

    if (rootArchive_.entries().empty() || rootArchive_.entries().size() > 4)
        return {XciError::InvalidRootPartitionSet};
    for (const auto& entry : rootArchive_.entries()) {
        if (!validRootPartitionName(entry.name))
            return {XciError::InvalidRootPartitionSet};
    }

    const Hfs0Entry* secureEntry = rootArchive_.findEntry("secure");
    if (secureEntry == nullptr) return {XciError::SecurePartitionMissing};

    // Authenticate every declared root partition prefix, not just secure.
    // Hashing is streamed in bounded chunks and has a cumulative work limit.
    size_t rootHashesVerified = 0;
    uint64_t rootHashBytesVerified = 0;
    for (const auto& entry : rootArchive_.entries()) {
        if (entry.hashedSize > kMaximumAggregateRootHashBytes ||
            rootHashBytesVerified > kMaximumAggregateRootHashBytes - entry.hashedSize)
            return {XciError::SecureHashBudgetExceeded};
        const auto hash = rootArchive_.verifyEntryHash(
            rootSource_, entry.name, Hfs0Archive::kDefaultChunkBytes);
        if (!hash.ok()) {
            return {hash.error == Hfs0Error::SourceChanged
                ? XciError::SourceChanged : XciError::SecurePartitionHashFailed};
        }
        ++rootHashesVerified;
        rootHashBytesVerified += hash.bytesHashed;
    }

    try {
        secureSource_ = std::make_unique<Hfs0EntryByteSource>(
            rootArchive_, rootSource_, "secure");
        if (!secureSource_->isValid()) return {XciError::SecurePartitionParseFailed};
        const auto secureParsed = secureArchive_.parse(*secureSource_);
        if (!secureParsed.ok()) return {XciError::SecurePartitionParseFailed};

        XciInspectionResult result{};
        result.rootPartitionCount = rootArchive_.entries().size();
        result.secureEntryCount = secureArchive_.entries().size();
        result.rootHeaderHashVerified = true;
        result.rootPartitionHashesVerified = rootHashesVerified;
        result.rootPartitionHashBytesVerified = rootHashBytesVerified;
        result.securePartitionHashVerified = true;
        for (const auto& entry : secureArchive_.entries()) {
            if (entry.name.size() >= 4u &&
                entry.name.compare(entry.name.size() - 4u, 4u, ".nca") == 0)
                ++result.secureNcaCount;
            if (entry.hashedSize > Hfs0Archive::kMaximumHashBytes ||
                result.secureHashBytesVerified >
                    kMaximumAggregateSecureHashBytes - entry.hashedSize)
                return {XciError::SecureHashBudgetExceeded};
            const auto hash = secureArchive_.verifyEntryHash(
                *secureSource_, entry.name, Hfs0Archive::kDefaultChunkBytes);
            if (!hash.ok()) {
                return {hash.error == Hfs0Error::SourceChanged
                    ? XciError::SourceChanged : XciError::SecureEntryHashFailed};
            }
            ++result.secureEntryHashesVerified;
            result.secureHashBytesVerified += hash.bytesHashed;
        }

        packageIdHex_ = toHex(cardHeader.data() + 0x110, 8);
        rootHfs0Offset_ = rootOffset;
        rootHeaderSize_ = headerSize;
        result.error = XciError::None;
        return result;
    } catch (const std::bad_alloc&) {
        return {XciError::AllocationFailure};
    }
}

} // namespace peanuts::content
