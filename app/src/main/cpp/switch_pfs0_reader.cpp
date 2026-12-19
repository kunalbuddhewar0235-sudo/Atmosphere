#include "switch_pfs0_reader.h"
#include "peanuts_rust_core_ffi.h"

#include <algorithm>
#include <array>
#include <limits>
#include <new>
#include <utility>

namespace peanuts::content {
namespace {

uint32_t readU32(const uint8_t* bytes) {
    return static_cast<uint32_t>(bytes[0]) |
           (static_cast<uint32_t>(bytes[1]) << 8u) |
           (static_cast<uint32_t>(bytes[2]) << 16u) |
           (static_cast<uint32_t>(bytes[3]) << 24u);
}

uint64_t readU64(const uint8_t* bytes) {
    return static_cast<uint64_t>(readU32(bytes)) |
           (static_cast<uint64_t>(readU32(bytes + 4)) << 32u);
}

struct FileRange {
    uint64_t begin = 0;
    uint64_t end = 0;
};

bool isSafePackageName(const std::string& name) {
    if (name.empty() || name == "." || name == "..") return false;
    for (const unsigned char ch : name) {
        if (ch < 0x20u || ch == 0x7Fu || ch == '/' || ch == '\\')
            return false;
    }
    return true;
}

} // namespace

Pfs0ParseResult Pfs0Archive::parse(const ReadOnlyByteSource& source) {
    if (!source.isStable()) return {Pfs0Error::SourceChanged, 0};
    const uint64_t sourceSize = source.size();
    if (sourceSize < kHeaderSize) return {Pfs0Error::HeaderTooSmall, 0};

    std::array<uint8_t, static_cast<size_t>(kHeaderSize)> header{};
    if (!source.readAt(0, header.data(), header.size()))
        return {(!source.isStable() || source.size() != sourceSize)
            ? Pfs0Error::SourceChanged : Pfs0Error::HeaderReadFailed, 0};
    if (!source.isStable() || source.size() != sourceSize)
        return {Pfs0Error::SourceChanged, 0};

    const uint32_t entryCount = static_cast<uint32_t>(header[4]) |
        (static_cast<uint32_t>(header[5]) << 8u) |
        (static_cast<uint32_t>(header[6]) << 16u) |
        (static_cast<uint32_t>(header[7]) << 24u);
    const uint32_t stringTableSize = static_cast<uint32_t>(header[8]) |
        (static_cast<uint32_t>(header[9]) << 8u) |
        (static_cast<uint32_t>(header[10]) << 16u) |
        (static_cast<uint32_t>(header[11]) << 24u);
    if (entryCount > kMaximumEntryCount)
        return {Pfs0Error::EntryCountOutOfRange, 0};
    if (stringTableSize > kMaximumStringTableSize)
        return {Pfs0Error::StringTableTooLarge, 0};

    const uint64_t entryTableSize = static_cast<uint64_t>(entryCount) * kEntrySize;
    if (entryTableSize > sourceSize - kHeaderSize)
        return {Pfs0Error::MetadataOutOfBounds, 0};
    const uint64_t stringTableOffset = kHeaderSize + entryTableSize;
    if (static_cast<uint64_t>(stringTableSize) > sourceSize - stringTableOffset)
        return {Pfs0Error::MetadataOutOfBounds, 0};
    const uint64_t dataRegionOffset = stringTableOffset + stringTableSize;
    const uint64_t dataRegionSize = sourceSize - dataRegionOffset;

    try {
        std::vector<uint8_t> rawEntries(static_cast<size_t>(entryTableSize));
        std::vector<uint8_t> stringTable(static_cast<size_t>(stringTableSize));
        if (!rawEntries.empty() &&
            !source.readAt(kHeaderSize, rawEntries.data(), rawEntries.size()))
            return {(!source.isStable() || source.size() != sourceSize)
                ? Pfs0Error::SourceChanged : Pfs0Error::EntryTableReadFailed, 0};
        if (!source.isStable() || source.size() != sourceSize)
            return {Pfs0Error::SourceChanged, 0};
        if (!stringTable.empty() &&
            !source.readAt(stringTableOffset, stringTable.data(), stringTable.size()))
            return {(!source.isStable() || source.size() != sourceSize)
                ? Pfs0Error::SourceChanged : Pfs0Error::StringTableReadFailed, 0};
        if (!source.isStable() || source.size() != sourceSize)
            return {Pfs0Error::SourceChanged, 0};

        std::vector<PeanutsPfs0EntryFfi> parsedEntries(entryCount);
        PeanutsPfs0ResultFfi rustResult{};
        const int32_t status = peanuts_pfs0_validate_metadata(
            header.data(), header.size(),
            rawEntries.empty() ? nullptr : rawEntries.data(), rawEntries.size(),
            stringTable.empty() ? nullptr : stringTable.data(), stringTable.size(),
            dataRegionSize,
            parsedEntries.empty() ? nullptr : parsedEntries.data(), parsedEntries.size(),
            &rustResult);
        if (status != 0) {
            // Preserve the established public C++ error enum while Rust owns
            // the wire-format validation and reports the failing entry index.
            Pfs0Error error = Pfs0Error::InvalidMagic;
            switch (status) {
                case 1: error = Pfs0Error::InvalidMagic; break;
                case 2: error = Pfs0Error::HeaderTooSmall; break;
                case 3: error = Pfs0Error::InvalidMagic; break;
                case 4: error = Pfs0Error::EntryCountOutOfRange; break;
                case 5: error = Pfs0Error::StringTableTooLarge; break;
                case 6: error = Pfs0Error::MetadataOutOfBounds; break;
                case 7: error = Pfs0Error::InvalidNameOffset; break;
                case 8: error = Pfs0Error::UnterminatedName; break;
                case 9: error = Pfs0Error::EmptyName; break;
                case 10: error = Pfs0Error::InvalidName; break;
                case 11: error = Pfs0Error::DuplicateName; break;
                case 12: error = Pfs0Error::FileRangeOutOfBounds; break;
                case 13: error = Pfs0Error::OverlappingFileRanges; break;
                case 14: error = Pfs0Error::AllocationFailure; break;
                default: error = Pfs0Error::InvalidMagic; break;
            }
            return {error, rustResult.entry_index};
        }
        if (!source.isStable() || source.size() != sourceSize)
            return {Pfs0Error::SourceChanged, rustResult.entry_count};

        std::vector<Pfs0Entry> candidateEntries;
        candidateEntries.reserve(rustResult.entry_count);
        for (uint32_t i = 0; i < rustResult.entry_count; ++i) {
            const auto& entry = parsedEntries[i];
            const uint64_t nameEnd = static_cast<uint64_t>(entry.name_offset) +
                                     entry.name_length;
            if (nameEnd >= stringTable.size() || stringTable[nameEnd] != 0)
                return {Pfs0Error::InvalidName, i};
            candidateEntries.push_back({
                std::string(
                    stringTable.begin() + entry.name_offset,
                    stringTable.begin() + static_cast<size_t>(nameEnd)),
                entry.file_offset,
                entry.file_size,
            });
        }
        if (!source.isStable() || source.size() != sourceSize)
            return {Pfs0Error::SourceChanged, candidateEntries.size()};

        entries_.swap(candidateEntries);
        sourceSize_ = sourceSize;
        parsedSource_ = &source;
        dataRegionOffset_ = dataRegionOffset;
        dataRegionSize_ = dataRegionSize;
        parsed_ = true;
        ++parseGeneration_;
        if (parseGeneration_ == 0) ++parseGeneration_;
        return {Pfs0Error::None, entries_.size()};
    } catch (const std::bad_alloc&) {
        return {Pfs0Error::AllocationFailure, 0};
    }
}

const Pfs0Entry* Pfs0Archive::findEntry(const std::string& name) const {
    if (!parsed_) return nullptr;
    const auto it = std::find_if(
        entries_.begin(), entries_.end(),
        [&name](const Pfs0Entry& entry) { return entry.name == name; });
    return it == entries_.end() ? nullptr : &*it;
}

Pfs0EntryByteSource::Pfs0EntryByteSource(
    const Pfs0Archive& archive, const ReadOnlyByteSource& source,
    const std::string& entryName) {
    if (!archive.isSource(source)) return;
    const uint64_t sourceSize = source.size();
    if (sourceSize != archive.parsedSourceSize()) return;
    const Pfs0Entry* const entry = archive.findEntry(entryName);
    if (entry == nullptr) return;

    const uint64_t dataRegionOffset = archive.dataRegionOffset();
    const uint64_t dataRegionSize = archive.dataRegionSize();
    if (dataRegionOffset > sourceSize ||
        entry->offset > dataRegionSize ||
        entry->size > dataRegionSize - entry->offset)
        return;
    const uint64_t absoluteOffset = dataRegionOffset + entry->offset;
    if (absoluteOffset > sourceSize ||
        entry->size > sourceSize - absoluteOffset)
        return;

    source_ = &source;
    sourceSize_ = sourceSize;
    absoluteOffset_ = absoluteOffset;
    entrySize_ = entry->size;
}

bool Pfs0EntryByteSource::isValid() const {
    return source_ != nullptr && source_->isStable() &&
           source_->size() == sourceSize_;
}

bool Pfs0EntryByteSource::isStable() const {
    return isValid();
}

uint64_t Pfs0EntryByteSource::size() const {
    return isValid() ? entrySize_ : 0;
}

bool Pfs0EntryByteSource::readAt(
    uint64_t offset, uint8_t* destination, size_t size) const {
    if (!isValid() || (size != 0 && destination == nullptr)) return false;
    const uint64_t requested = static_cast<uint64_t>(size);
    if (offset > entrySize_ || requested > entrySize_ - offset)
        return false;
    if (size == 0) return true;

    // Constructor validation proves absoluteOffset_ + entrySize_ is within the
    // original source. The subtraction checks above prove this read is too.
    if (!source_->readAt(absoluteOffset_ + offset, destination, size))
        return false;
    // Reject a read if the package was truncated/extended while it was served.
    return source_->isStable() && source_->size() == sourceSize_;
}

Pfs0Error Pfs0Archive::readEntry(const ReadOnlyByteSource& source,
                                 const std::string& name,
                                 std::vector<uint8_t>& output,
                                 uint64_t maximumBytes) const {
    if (!isSource(source) || (!source.isStable() || source.size() != sourceSize_))
        return Pfs0Error::SourceChanged;
    const Pfs0Entry* const entry = findEntry(name);
    if (!entry) return Pfs0Error::EntryNotFound;
    if (entry->size > maximumBytes ||
        entry->size > std::numeric_limits<size_t>::max())
        return Pfs0Error::FileTooLarge;

    try {
        std::vector<uint8_t> candidate(static_cast<size_t>(entry->size));
        if (!candidate.empty()) {
            const uint64_t absoluteOffset = dataRegionOffset_ + entry->offset;
            if (!source.readAt(absoluteOffset, candidate.data(), candidate.size()))
                return (!source.isStable() || source.size() != sourceSize_)
                    ? Pfs0Error::SourceChanged : Pfs0Error::FileReadFailed;
            if ((!source.isStable() || source.size() != sourceSize_))
                return Pfs0Error::SourceChanged;
        }
        output.swap(candidate);
        return Pfs0Error::None;
    } catch (const std::bad_alloc&) {
        return Pfs0Error::AllocationFailure;
    }
}


Pfs0Error Pfs0Archive::forEachEntryChunk(
    const ReadOnlyByteSource& source, const std::string& name,
    const EntryChunkVisitor& visitor, size_t chunkBytes) const {
    if (!isSource(source) || !source.isStable() || source.size() != sourceSize_)
        return Pfs0Error::SourceChanged;
    const Pfs0Entry* const entry = findEntry(name);
    if (!entry) return Pfs0Error::EntryNotFound;
    if (chunkBytes == 0 || chunkBytes > kMaximumChunkBytes)
        return Pfs0Error::InvalidChunkSize;
    if (!visitor) return Pfs0Error::InvalidVisitor;

    // The visitor is caller code and may synchronously re-enter parse() on
    // this archive. Snapshot all entry/source offsets before invoking it;
    // detect a committed reparse before any subsequent chunk uses that state.
    const uint64_t streamGeneration = parseGeneration_;
    const uint64_t streamSourceSize = sourceSize_;
    const uint64_t streamDataRegionOffset = dataRegionOffset_;
    const uint64_t entryOffset = entry->offset;
    const uint64_t entrySize = entry->size;
    if (entrySize == 0) return Pfs0Error::None;

    try {
        std::vector<uint8_t> buffer(
            static_cast<size_t>(std::min<uint64_t>(entrySize, chunkBytes)));
        uint64_t consumed = 0;
        while (consumed < entrySize) {
            if (parseGeneration_ != streamGeneration)
                return Pfs0Error::ArchiveChanged;
            const size_t count = static_cast<size_t>(
                std::min<uint64_t>(entrySize - consumed, chunkBytes));
            const uint64_t absoluteOffset =
                streamDataRegionOffset + entryOffset + consumed;
            if (!source.isStable() || source.size() != streamSourceSize)
                return Pfs0Error::SourceChanged;
            if (!source.readAt(absoluteOffset, buffer.data(), count)) {
                return (!source.isStable() || source.size() != streamSourceSize)
                    ? Pfs0Error::SourceChanged : Pfs0Error::FileReadFailed;
            }
            if (!source.isStable() || source.size() != streamSourceSize)
                return Pfs0Error::SourceChanged;

            bool accepted = false;
            try {
                accepted = visitor(buffer.data(), count, consumed);
            } catch (...) {
                return Pfs0Error::VisitorException;
            }
            if (parseGeneration_ != streamGeneration)
                return Pfs0Error::ArchiveChanged;
            if (!source.isStable() || source.size() != streamSourceSize)
                return Pfs0Error::SourceChanged;
            if (!accepted) return Pfs0Error::VisitorRejected;
            consumed += count;
        }
        return Pfs0Error::None;
    } catch (const std::bad_alloc&) {
        return Pfs0Error::AllocationFailure;
    }
}

} // namespace peanuts::content
