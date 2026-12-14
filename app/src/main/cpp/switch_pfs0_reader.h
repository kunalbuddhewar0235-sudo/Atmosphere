#pragma once

#include <cstddef>
#include <cstdint>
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
};

enum class Pfs0Error : uint8_t {
    None,
    SourceChanged,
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
    EntryRangeOutOfBounds,
    InvalidReadDestination,
    EntryRangeReadFailed,
    AllocationFailure,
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

    Pfs0ParseResult parse(const ReadOnlyByteSource& source);

    const Pfs0Entry* findEntry(const std::string& name) const;
    const std::vector<Pfs0Entry>& entries() const { return entries_; }
    uint64_t dataRegionOffset() const { return dataRegionOffset_; }
    uint64_t dataRegionSize() const { return dataRegionSize_; }
    uint64_t parsedSourceSize() const { return sourceSize_; }
    bool isParsed() const { return parsed_; }

    // Reads one entry into a temporary buffer and replaces output only after
    // the complete read succeeds. Large entries are intentionally opt-in.
    Pfs0Error readEntry(
        const ReadOnlyByteSource& source, const std::string& name,
        std::vector<uint8_t>& output,
        uint64_t maximumBytes = kDefaultMaximumReadBytes) const;

    // Reads a bounded slice directly into caller-owned storage. This is the
    // preferred path for large NCA/ExeFS entries: callers can inspect or stream
    // content in fixed-size chunks without allocating the complete entry.
    Pfs0Error readEntryRange(
        const ReadOnlyByteSource& source, const std::string& name,
        uint64_t entryOffset, uint8_t* destination, size_t byteCount) const;

private:
    std::vector<Pfs0Entry> entries_;
    uint64_t sourceSize_ = 0;
    uint64_t dataRegionOffset_ = 0;
    uint64_t dataRegionSize_ = 0;
    bool parsed_ = false;
};

} // namespace peanuts::content
