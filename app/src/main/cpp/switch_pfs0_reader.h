#pragma once

#include <cstddef>
#include <cstdint>
#include <functional>
#include <string>
#include <vector>

namespace peanuts::content {

// Read-only random-access input. Android file descriptors, SAF-backed files,
// memory-mapped files and test buffers can implement this without loading an
// entire multi-gigabyte NSP into memory.
class ReadOnlyByteSource {
public:
    virtual ~ReadOnlyByteSource() = default;
    virtual uint64_t size() const = 0;
    virtual bool readAt(uint64_t offset, uint8_t* destination, size_t size) const = 0;
    // Sources that can inspect backing-file identity/version override this.
    // The default preserves the contract for immutable test/memory sources.
    virtual bool isStable() const { return true; }
};

enum class Pfs0Error : uint8_t {
    None,
    SourceChanged,
    ArchiveChanged,
    HeaderTooSmall,
    HeaderReadFailed,
    InvalidMagic,
    EntryCountOutOfRange,
    StringTableTooLarge,
    MetadataOutOfBounds,
    EntryTableReadFailed,
    StringTableReadFailed,
    InvalidNameOffset,
    UnterminatedName,
    EmptyName,
    InvalidName,
    DuplicateName,
    FileRangeOutOfBounds,
    OverlappingFileRanges,
    EntryNotFound,
    FileTooLarge,
    FileReadFailed,
    AllocationFailure,
    InvalidChunkSize,
    InvalidVisitor,
    VisitorRejected,
    VisitorException,
};

struct Pfs0Entry {
    std::string name;
    uint64_t offset = 0; // Relative to the PFS0 file-data region.
    uint64_t size = 0;
};

struct Pfs0ParseResult {
    Pfs0Error error = Pfs0Error::None;
    size_t entryCount = 0;

    bool ok() const { return error == Pfs0Error::None; }
};

// Bounds-checked parser for the standard PFS0 package filesystem used by NSP
// containers. It parses metadata only; it does not decrypt or interpret NCA
// content, verify signatures, or claim that a package is launchable.
class Pfs0Archive {
public:
    static constexpr uint64_t kHeaderSize = 0x10;
    static constexpr uint64_t kEntrySize = 0x18;
    static constexpr uint32_t kMaximumEntryCount = 0x10000;
    static constexpr uint32_t kMaximumStringTableSize = 8u * 1024u * 1024u;
    static constexpr uint64_t kDefaultMaximumReadBytes = 16u * 1024u * 1024u;

    // A successful parse binds metadata to the exact source object. The source
    // object must remain alive and immutable while entry reads use this archive.
    // A failed re-parse preserves the previous metadata and its source binding.
    Pfs0ParseResult parse(const ReadOnlyByteSource& source);

    const Pfs0Entry* findEntry(const std::string& name) const;
    const std::vector<Pfs0Entry>& entries() const { return entries_; }
    uint64_t dataRegionOffset() const { return dataRegionOffset_; }
    uint64_t dataRegionSize() const { return dataRegionSize_; }
    uint64_t parsedSourceSize() const { return sourceSize_; }
    bool isParsed() const { return parsed_; }
    // Reads must use the exact source object that produced the committed metadata.
    // Size equality alone cannot distinguish different same-sized NSP files.
    bool isSource(const ReadOnlyByteSource& source) const {
        return parsed_ && parsedSource_ == &source;
    }

    // Streams an entry through a bounded reusable buffer. The visitor receives
    // (chunk bytes, chunk size, entry-relative offset). A false return or
    // exception stops iteration; earlier chunks may already have been consumed.
    // Source size is rechecked between chunks so truncation/extension aborts
    // streaming. Same-size rewrites still require the caller's immutable-source
    // guarantee. Chunk size is capped to protect Android memory headroom.
    using EntryChunkVisitor =
        std::function<bool(const uint8_t*, size_t, uint64_t)>;
    static constexpr size_t kDefaultChunkBytes = 256u * 1024u;
    static constexpr size_t kMaximumChunkBytes = 1024u * 1024u;
    Pfs0Error forEachEntryChunk(
        const ReadOnlyByteSource& source, const std::string& name,
        const EntryChunkVisitor& visitor,
        size_t chunkBytes = kDefaultChunkBytes) const;

    // Reads one entry into a temporary buffer and replaces output only after
    // the complete read succeeds. Large entries are intentionally opt-in.
    // Entry reads require the same ReadOnlyByteSource object used by parse().
    Pfs0Error readEntry(
        const ReadOnlyByteSource& source, const std::string& name,
        std::vector<uint8_t>& output,
        uint64_t maximumBytes = kDefaultMaximumReadBytes) const;

private:
    std::vector<Pfs0Entry> entries_;
    uint64_t sourceSize_ = 0;
    const ReadOnlyByteSource* parsedSource_ = nullptr;
    uint64_t dataRegionOffset_ = 0;
    uint64_t dataRegionSize_ = 0;
    bool parsed_ = false;
    // Detect successful reparses performed synchronously by streaming visitors.
    uint64_t parseGeneration_ = 0;
};

// A zero-copy, bounds-checked view over one validated PFS0 entry. The
// underlying source and archive metadata must outlive this view. A parent
// source-size change invalidates every subsequent read; entry bytes are never
// materialized as a whole, making this suitable for multi-gigabyte NCA files.
class Pfs0EntryByteSource final : public ReadOnlyByteSource {
public:
    Pfs0EntryByteSource(const Pfs0Archive& archive,
                        const ReadOnlyByteSource& source,
                        const std::string& entryName);

    bool isValid() const;
    uint64_t size() const override;
    bool readAt(uint64_t offset, uint8_t* destination, size_t size) const override;
    bool isStable() const override;

private:
    const ReadOnlyByteSource* source_ = nullptr;
    uint64_t sourceSize_ = 0;
    uint64_t absoluteOffset_ = 0;
    uint64_t entrySize_ = 0;
};

} // namespace peanuts::content
