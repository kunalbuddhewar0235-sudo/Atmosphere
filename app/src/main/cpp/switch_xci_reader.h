#pragma once

#include "switch_hfs0_reader.h"

#include <cstddef>
#include <cstdint>
#include <memory>
#include <string>
#include <vector>

namespace peanuts::content {

enum class XciError : uint8_t {
    None,
    SourceChanged,
    HeaderTooSmall,
    CardHeaderReadFailed,
    InvalidCardHeaderMagic,
    UnsupportedPartitionOffset,
    InvalidPartitionHeaderSize,
    PartitionHeaderOutOfBounds,
    RootHfs0ParseFailed,
    RootHeaderSizeMismatch,
    RootHeaderHashReadFailed,
    RootHeaderHashMismatch,
    InvalidRootPartitionSet,
    SecurePartitionMissing,
    SecurePartitionHashFailed,
    SecurePartitionParseFailed,
    SecureEntryHashFailed,
    SecureHashBudgetExceeded,
    AllocationFailure,
};

struct XciInspectionResult {
    XciError error = XciError::None;
    size_t rootPartitionCount = 0;
    size_t secureEntryCount = 0;
    size_t secureNcaCount = 0;
    size_t rootPartitionHashesVerified = 0;
    uint64_t rootPartitionHashBytesVerified = 0;
    size_t secureEntryHashesVerified = 0;
    uint64_t secureHashBytesVerified = 0;
    bool rootHeaderHashVerified = false;
    bool securePartitionHashVerified = false;
    bool ok() const { return error == XciError::None; }
};

// Bounded XCI structure inspector. It validates the retail CardHeader magic,
// root HFS0 metadata hash and the secure partition's HFS0 entry hashes. It does
// not verify the RSA card-header signature, decrypt gamecard data, process
// NCAs, or claim that the XCI can be launched.
class XciReader {
public:
    static constexpr uint64_t kCardHeaderOffset = 0x1000;
    static constexpr size_t kCardHeaderBytes = 0x200;
    static constexpr uint64_t kExpectedRootHfs0Offset = 0x10000;
    static constexpr uint64_t kMaximumRootHeaderBytes = 16u * 1024u * 1024u;
    static constexpr uint64_t kMaximumAggregateRootHashBytes = 64u * 1024u * 1024u;
    static constexpr uint64_t kMaximumAggregateSecureHashBytes = 64u * 1024u * 1024u;

    XciInspectionResult parse(const ReadOnlyByteSource& source);

    const Hfs0Archive& rootArchive() const { return rootArchive_; }
    const Hfs0Archive& secureArchive() const { return secureArchive_; }
    // Returns a bounded zero-copy view into one secure-partition entry. The
    // XciReader must outlive the returned view because it owns the parent slice.
    std::unique_ptr<Hfs0EntryByteSource> openSecureEntrySource(
        const std::string& entryName) const;
    uint64_t rootHfs0Offset() const { return rootHfs0Offset_; }
    uint64_t rootHeaderSize() const { return rootHeaderSize_; }
    const std::string& packageIdHex() const { return packageIdHex_; }

private:
    class SliceSource final : public ReadOnlyByteSource {
    public:
        void bind(const ReadOnlyByteSource& parent, uint64_t offset, uint64_t size);
        uint64_t size() const override;
        bool readAt(uint64_t offset, uint8_t* destination, size_t size) const override;
        bool isStable() const override;
    private:
        const ReadOnlyByteSource* parent_ = nullptr;
        uint64_t parentSize_ = 0;
        uint64_t offset_ = 0;
        uint64_t size_ = 0;
    };

    SliceSource rootSource_;
    std::unique_ptr<Hfs0EntryByteSource> secureSource_;
    Hfs0Archive rootArchive_;
    Hfs0Archive secureArchive_;
    uint64_t rootHfs0Offset_ = 0;
    uint64_t rootHeaderSize_ = 0;
    std::string packageIdHex_;
};

} // namespace peanuts::content
