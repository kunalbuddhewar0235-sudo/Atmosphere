#pragma once

#include "switch_pfs0_reader.h"

#include <array>
#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace peanuts::content {

struct Hfs0Entry {
    std::string name;
    uint64_t offset = 0; // Relative to the HFS0 raw-file-data region.
    uint64_t size = 0;
    uint32_t hashedSize = 0;
    std::array<uint8_t, 32> hash{};
};

enum class Hfs0Error : uint8_t {
    None, SourceChanged, HeaderTooSmall, HeaderReadFailed, InvalidMagic,
    EntryCountOutOfRange, StringTableTooLarge, MetadataOutOfBounds,
    EntryTableReadFailed, StringTableReadFailed, InvalidNameOffset,
    UnterminatedName, EmptyName, InvalidName, DuplicateName,
    FileRangeOutOfBounds, HashedRangeExceedsEntry, OverlappingFileRanges,
    EntryNotFound, WrongArchiveSource, InvalidChunkSize, HashRegionTooLarge,
    HashReadFailed, HashMismatch, AllocationFailure,
};

struct Hfs0ParseResult {
    Hfs0Error error = Hfs0Error::None;
    size_t entryCount = 0;
    bool ok() const { return error == Hfs0Error::None; }
};

struct Hfs0HashResult {
    Hfs0Error error = Hfs0Error::None;
    uint64_t bytesHashed = 0;
    bool ok() const { return error == Hfs0Error::None; }
};

class Hfs0Archive {
public:
    static constexpr uint64_t kHeaderSize = 0x10;
    static constexpr uint64_t kEntrySize = 0x40;
    static constexpr uint32_t kMaximumEntryCount = 0x10000;
    static constexpr uint32_t kMaximumStringTableSize = 8u * 1024u * 1024u;
    static constexpr uint64_t kMaximumHashBytes = 16u * 1024u * 1024u;
    static constexpr size_t kDefaultChunkBytes = 256u * 1024u;
    static constexpr size_t kMaximumChunkBytes = 1024u * 1024u;

    Hfs0ParseResult parse(const ReadOnlyByteSource& source);
    bool isParsed() const { return parsed_; }
    bool isSource(const ReadOnlyByteSource& source) const {
        return parsed_ && parsedSource_ == &source;
    }
    const std::vector<Hfs0Entry>& entries() const { return entries_; }
    const Hfs0Entry* findEntry(const std::string& name) const;
    uint64_t dataRegionOffset() const { return dataRegionOffset_; }
    uint64_t dataRegionSize() const { return dataRegionSize_; }
    uint64_t parsedSourceSize() const { return sourceSize_; }
    Hfs0HashResult verifyEntryHash(
        const ReadOnlyByteSource& source, const std::string& name,
        size_t chunkBytes = kDefaultChunkBytes) const;

private:
    std::vector<Hfs0Entry> entries_;
    uint64_t sourceSize_ = 0;
    const ReadOnlyByteSource* parsedSource_ = nullptr;
    uint64_t dataRegionOffset_ = 0;
    uint64_t dataRegionSize_ = 0;
    bool parsed_ = false;
};

class Hfs0EntryByteSource final : public ReadOnlyByteSource {
public:
    Hfs0EntryByteSource(const Hfs0Archive& archive,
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
