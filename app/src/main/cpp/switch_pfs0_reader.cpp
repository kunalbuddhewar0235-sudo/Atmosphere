#include "switch_pfs0_reader.h"

#include <algorithm>
#include <array>
#include <limits>
#include <new>
#include <unordered_set>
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
    if ((!source.isStable() || source.size() != sourceSize))
        return {Pfs0Error::SourceChanged, 0};
    if (header[0] != 'P' || header[1] != 'F' ||
        header[2] != 'S' || header[3] != '0')
        return {Pfs0Error::InvalidMagic, 0};

    const uint32_t entryCount = readU32(header.data() + 4);
    const uint32_t stringTableSize = readU32(header.data() + 8);
    if (entryCount > kMaximumEntryCount)
        return {Pfs0Error::EntryCountOutOfRange, 0};
    if (stringTableSize > kMaximumStringTableSize)
        return {Pfs0Error::StringTableTooLarge, 0};

    const uint64_t entryTableSize =
        static_cast<uint64_t>(entryCount) * kEntrySize;
    if (entryTableSize > sourceSize - kHeaderSize)
        return {Pfs0Error::MetadataOutOfBounds, 0};
    const uint64_t stringTableOffset = kHeaderSize + entryTableSize;
    if (static_cast<uint64_t>(stringTableSize) >
        sourceSize - stringTableOffset)
        return {Pfs0Error::MetadataOutOfBounds, 0};
    const uint64_t dataRegionOffset =
        stringTableOffset + static_cast<uint64_t>(stringTableSize);
    const uint64_t dataRegionSize = sourceSize - dataRegionOffset;

    try {
        std::vector<uint8_t> rawEntries(static_cast<size_t>(entryTableSize));
        std::vector<uint8_t> stringTable(static_cast<size_t>(stringTableSize));
        if (!rawEntries.empty() &&
            !source.readAt(kHeaderSize, rawEntries.data(), rawEntries.size()))
            return {(!source.isStable() || source.size() != sourceSize)
                ? Pfs0Error::SourceChanged : Pfs0Error::EntryTableReadFailed, 0};
        if ((!source.isStable() || source.size() != sourceSize))
            return {Pfs0Error::SourceChanged, 0};
        if (!stringTable.empty() &&
            !source.readAt(stringTableOffset, stringTable.data(), stringTable.size()))
            return {(!source.isStable() || source.size() != sourceSize)
                ? Pfs0Error::SourceChanged : Pfs0Error::StringTableReadFailed, 0};
        if ((!source.isStable() || source.size() != sourceSize))
            return {Pfs0Error::SourceChanged, 0};

        std::vector<Pfs0Entry> candidateEntries;
        candidateEntries.reserve(entryCount);
        std::vector<FileRange> fileRanges;
        fileRanges.reserve(entryCount);
        std::unordered_set<std::string> uniqueNames;
        uniqueNames.reserve(entryCount);

        for (uint32_t i = 0; i < entryCount; ++i) {
            const uint8_t* const raw =
                rawEntries.data() + static_cast<size_t>(i) *
                                       static_cast<size_t>(kEntrySize);
            const uint64_t fileOffset = readU64(raw);
            const uint64_t fileSize = readU64(raw + 8);
            const uint32_t nameOffset = readU32(raw + 16);

            if (nameOffset >= stringTable.size())
                return {Pfs0Error::InvalidNameOffset, i};

            const auto nameBegin = stringTable.begin() + nameOffset;
            const auto nameEnd = std::find(nameBegin, stringTable.end(), uint8_t{0});
            if (nameEnd == stringTable.end())
                return {Pfs0Error::UnterminatedName, i};
            if (nameEnd == nameBegin)
                return {Pfs0Error::EmptyName, i};

            std::string name(nameBegin, nameEnd);
            if (!isSafePackageName(name))
                return {Pfs0Error::InvalidName, i};
            if (!uniqueNames.emplace(name).second)
                return {Pfs0Error::DuplicateName, i};

            if (fileOffset > dataRegionSize ||
                fileSize > dataRegionSize - fileOffset)
                return {Pfs0Error::FileRangeOutOfBounds, i};

            if (fileSize != 0) {
                fileRanges.push_back({fileOffset, fileOffset + fileSize});
            }
            candidateEntries.push_back({std::move(name), fileOffset, fileSize});
        }

        std::sort(fileRanges.begin(), fileRanges.end(),
                  [](const FileRange& lhs, const FileRange& rhs) {
                      return lhs.begin < rhs.begin ||
                             (lhs.begin == rhs.begin && lhs.end < rhs.end);
                  });
        for (size_t i = 1; i < fileRanges.size(); ++i) {
            if (fileRanges[i].begin < fileRanges[i - 1].end)
                return {Pfs0Error::OverlappingFileRanges, i};
        }

        // Recheck source identity and timestamps at the transaction boundary.
        // This rejects same-size rewrites as well as size changes before metadata publication.
        if (!source.isStable() || source.size() != sourceSize)
            return {Pfs0Error::SourceChanged, candidateEntries.size()};

        // Commit parsed state only after every entry, name, data range and source version
        // have passed validation. A failed parse preserves old state.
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
