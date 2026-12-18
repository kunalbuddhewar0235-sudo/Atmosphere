#include "switch_hfs0_reader.h"

#include <algorithm>
#include <array>
#include <cstring>
#include <new>
#include <unordered_set>
#include <utility>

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
struct FileRange { uint64_t begin; uint64_t end; };
bool safeName(const std::string& name) {
    if (name.empty() || name == "." || name == "..") return false;
    for (const unsigned char ch : name)
        if (ch < 0x20u || ch == 0x7Fu || ch == '/' || ch == '\\') return false;
    return true;
}
bool digestEqual(const uint8_t* lhs, const uint8_t* rhs, size_t size) {
    uint8_t difference = 0;
    for (size_t i = 0; i < size; ++i)
        difference |= static_cast<uint8_t>(lhs[i] ^ rhs[i]);
    return difference == 0;
}
} // namespace

Hfs0ParseResult Hfs0Archive::parse(const ReadOnlyByteSource& source) {
    if (!source.isStable()) return {Hfs0Error::SourceChanged, 0};
    const uint64_t sourceSize = source.size();
    if (sourceSize < kHeaderSize) return {Hfs0Error::HeaderTooSmall, 0};

    std::array<uint8_t, static_cast<size_t>(kHeaderSize)> header{};
    if (!source.readAt(0, header.data(), header.size()))
        return {(!source.isStable() || source.size() != sourceSize)
            ? Hfs0Error::SourceChanged : Hfs0Error::HeaderReadFailed, 0};
    if (!source.isStable() || source.size() != sourceSize)
        return {Hfs0Error::SourceChanged, 0};
    if (header[0] != 'H' || header[1] != 'F' ||
        header[2] != 'S' || header[3] != '0')
        return {Hfs0Error::InvalidMagic, 0};

    const uint32_t count = readU32(header.data() + 4);
    const uint32_t stringsSize = readU32(header.data() + 8);
    if (count > kMaximumEntryCount) return {Hfs0Error::EntryCountOutOfRange, 0};
    if (stringsSize > kMaximumStringTableSize) return {Hfs0Error::StringTableTooLarge, 0};

    const uint64_t tableSize = static_cast<uint64_t>(count) * kEntrySize;
    if (tableSize > sourceSize - kHeaderSize)
        return {Hfs0Error::MetadataOutOfBounds, 0};
    const uint64_t stringsOffset = kHeaderSize + tableSize;
    if (static_cast<uint64_t>(stringsSize) > sourceSize - stringsOffset)
        return {Hfs0Error::MetadataOutOfBounds, 0};
    const uint64_t dataOffset = stringsOffset + stringsSize;
    const uint64_t dataSize = sourceSize - dataOffset;

    try {
        std::vector<uint8_t> rawEntries(static_cast<size_t>(tableSize));
        std::vector<uint8_t> strings(static_cast<size_t>(stringsSize));
        if (!rawEntries.empty() &&
            !source.readAt(kHeaderSize, rawEntries.data(), rawEntries.size()))
            return {(!source.isStable() || source.size() != sourceSize)
                ? Hfs0Error::SourceChanged : Hfs0Error::EntryTableReadFailed, 0};
        if (!source.isStable() || source.size() != sourceSize)
            return {Hfs0Error::SourceChanged, 0};
        if (!strings.empty() &&
            !source.readAt(stringsOffset, strings.data(), strings.size()))
            return {(!source.isStable() || source.size() != sourceSize)
                ? Hfs0Error::SourceChanged : Hfs0Error::StringTableReadFailed, 0};
        if (!source.isStable() || source.size() != sourceSize)
            return {Hfs0Error::SourceChanged, 0};

        std::vector<Hfs0Entry> candidate;
        std::vector<FileRange> ranges;
        std::unordered_set<std::string> names;
        candidate.reserve(count);
        ranges.reserve(count);
        names.reserve(count);

        for (uint32_t i = 0; i < count; ++i) {
            const uint8_t* const raw =
                rawEntries.data() + static_cast<size_t>(i) * static_cast<size_t>(kEntrySize);
            const uint64_t offset = readU64(raw);
            const uint64_t size = readU64(raw + 8);
            const uint32_t nameOffset = readU32(raw + 16);
            const uint32_t hashedSize = readU32(raw + 20);

            if (nameOffset >= strings.size()) return {Hfs0Error::InvalidNameOffset, i};
            const auto begin = strings.begin() + nameOffset;
            const auto end = std::find(begin, strings.end(), uint8_t{0});
            if (end == strings.end()) return {Hfs0Error::UnterminatedName, i};
            if (end == begin) return {Hfs0Error::EmptyName, i};
            std::string name(begin, end);
            if (!safeName(name)) return {Hfs0Error::InvalidName, i};
            if (!names.emplace(name).second) return {Hfs0Error::DuplicateName, i};
            if (offset > dataSize || size > dataSize - offset)
                return {Hfs0Error::FileRangeOutOfBounds, i};
            if (static_cast<uint64_t>(hashedSize) > size)
                return {Hfs0Error::HashedRangeExceedsEntry, i};
            if (size != 0) ranges.push_back({offset, offset + size});

            Hfs0Entry entry{};
            entry.name = std::move(name);
            entry.offset = offset;
            entry.size = size;
            entry.hashedSize = hashedSize;
            std::copy_n(raw + 0x20, entry.hash.size(), entry.hash.begin());
            candidate.push_back(std::move(entry));
        }

        std::sort(ranges.begin(), ranges.end(),
            [](const FileRange& a, const FileRange& b) {
                return a.begin < b.begin || (a.begin == b.begin && a.end < b.end);
            });
        for (size_t i = 1; i < ranges.size(); ++i)
            if (ranges[i].begin < ranges[i - 1].end)
                return {Hfs0Error::OverlappingFileRanges, i};

        if (!source.isStable() || source.size() != sourceSize)
            return {Hfs0Error::SourceChanged, candidate.size()};

        entries_.swap(candidate);
        sourceSize_ = sourceSize;
        parsedSource_ = &source;
        dataRegionOffset_ = dataOffset;
        dataRegionSize_ = dataSize;
        parsed_ = true;
        return {Hfs0Error::None, entries_.size()};
    } catch (const std::bad_alloc&) {
        return {Hfs0Error::AllocationFailure, 0};
    }
}

const Hfs0Entry* Hfs0Archive::findEntry(const std::string& name) const {
    if (!parsed_) return nullptr;
    const auto it = std::find_if(entries_.begin(), entries_.end(),
        [&name](const Hfs0Entry& entry) { return entry.name == name; });
    return it == entries_.end() ? nullptr : &*it;
}

Hfs0HashResult Hfs0Archive::verifyEntryHash(
    const ReadOnlyByteSource& source, const std::string& name,
    size_t chunkBytes) const {
    if (!parsed_ || parsedSource_ != &source)
        return {Hfs0Error::WrongArchiveSource, 0};
    if (!source.isStable() || source.size() != sourceSize_)
        return {Hfs0Error::SourceChanged, 0};
    if (chunkBytes == 0 || chunkBytes > kMaximumChunkBytes)
        return {Hfs0Error::InvalidChunkSize, 0};
    const Hfs0Entry* const entry = findEntry(name);
    if (!entry) return {Hfs0Error::EntryNotFound, 0};
    if (entry->hashedSize > entry->size)
        return {Hfs0Error::HashedRangeExceedsEntry, 0};
    if (entry->hashedSize > kMaximumHashBytes)
        return {Hfs0Error::HashRegionTooLarge, 0};

    try {
        ams::crypto::Sha256Generator generator{};
        generator.Initialize();
        std::vector<uint8_t> buffer(chunkBytes);
        uint64_t offset = 0;
        while (offset < entry->hashedSize) {
            const size_t amount = static_cast<size_t>(
                std::min<uint64_t>(entry->hashedSize - offset, buffer.size()));
            const uint64_t readOffset = dataRegionOffset_ + entry->offset + offset;
            if (!source.readAt(readOffset, buffer.data(), amount))
                return {(!source.isStable() || source.size() != sourceSize_)
                    ? Hfs0Error::SourceChanged : Hfs0Error::HashReadFailed, offset};
            if (!source.isStable() || source.size() != sourceSize_)
                return {Hfs0Error::SourceChanged, offset};
            generator.Update(buffer.data(), amount);
            offset += amount;
        }
        std::array<uint8_t, 32> calculated{};
        generator.GetHash(calculated.data(), calculated.size());
        if (!source.isStable() || source.size() != sourceSize_)
            return {Hfs0Error::SourceChanged, offset};
        if (!digestEqual(calculated.data(), entry->hash.data(), calculated.size()))
            return {Hfs0Error::HashMismatch, offset};
        return {Hfs0Error::None, offset};
    } catch (const std::bad_alloc&) {
        return {Hfs0Error::AllocationFailure, 0};
    }
}

Hfs0EntryByteSource::Hfs0EntryByteSource(
    const Hfs0Archive& archive, const ReadOnlyByteSource& source,
    const std::string& entryName) {
    if (!archive.isSource(source) || source.size() != archive.parsedSourceSize()) return;
    const Hfs0Entry* const entry = archive.findEntry(entryName);
    if (!entry) return;
    const uint64_t dataOffset = archive.dataRegionOffset();
    const uint64_t dataSize = archive.dataRegionSize();
    if (dataOffset > source.size() || entry->offset > dataSize ||
        entry->size > dataSize - entry->offset) return;
    const uint64_t absoluteOffset = dataOffset + entry->offset;
    if (absoluteOffset > source.size() || entry->size > source.size() - absoluteOffset) return;
    source_ = &source;
    sourceSize_ = source.size();
    absoluteOffset_ = absoluteOffset;
    entrySize_ = entry->size;
}
bool Hfs0EntryByteSource::isValid() const {
    return source_ && source_->isStable() && source_->size() == sourceSize_;
}
bool Hfs0EntryByteSource::isStable() const { return isValid(); }
uint64_t Hfs0EntryByteSource::size() const { return isValid() ? entrySize_ : 0; }
bool Hfs0EntryByteSource::readAt(uint64_t offset, uint8_t* destination, size_t size) const {
    if (!isValid() || (size != 0 && destination == nullptr)) return false;
    const uint64_t bytes = static_cast<uint64_t>(size);
    if (offset > entrySize_ || bytes > entrySize_ - offset) return false;
    if (size == 0) return true;
    if (!source_->readAt(absoluteOffset_ + offset, destination, size)) return false;
    return isValid();
}
} // namespace peanuts::content
