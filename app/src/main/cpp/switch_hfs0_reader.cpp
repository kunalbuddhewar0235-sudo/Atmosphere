#include "switch_hfs0_reader.h"
#include "peanuts_rust_core_ffi.h"

#include <algorithm>
#include <array>
#include <new>
#include <utility>

#include <vapours/crypto/crypto_sha256_generator.hpp>

namespace peanuts::content {
namespace {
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

    const uint32_t entryCount =
        static_cast<uint32_t>(header[4]) |
        (static_cast<uint32_t>(header[5]) << 8u) |
        (static_cast<uint32_t>(header[6]) << 16u) |
        (static_cast<uint32_t>(header[7]) << 24u);
    const uint32_t stringTableSize =
        static_cast<uint32_t>(header[8]) |
        (static_cast<uint32_t>(header[9]) << 8u) |
        (static_cast<uint32_t>(header[10]) << 16u) |
        (static_cast<uint32_t>(header[11]) << 24u);
    if (entryCount > kMaximumEntryCount)
        return {Hfs0Error::EntryCountOutOfRange, 0};
    if (stringTableSize > kMaximumStringTableSize)
        return {Hfs0Error::StringTableTooLarge, 0};

    const uint64_t entryTableSize =
        static_cast<uint64_t>(entryCount) * kEntrySize;
    if (entryTableSize > sourceSize - kHeaderSize)
        return {Hfs0Error::MetadataOutOfBounds, 0};
    const uint64_t stringTableOffset = kHeaderSize + entryTableSize;
    if (static_cast<uint64_t>(stringTableSize) >
        sourceSize - stringTableOffset)
        return {Hfs0Error::MetadataOutOfBounds, 0};
    const uint64_t dataRegionOffset = stringTableOffset + stringTableSize;
    const uint64_t dataRegionSize = sourceSize - dataRegionOffset;

    try {
        std::vector<uint8_t> rawEntries(static_cast<size_t>(entryTableSize));
        std::vector<uint8_t> strings(static_cast<size_t>(stringTableSize));
        if (!rawEntries.empty() &&
            !source.readAt(kHeaderSize, rawEntries.data(), rawEntries.size()))
            return {(!source.isStable() || source.size() != sourceSize)
                ? Hfs0Error::SourceChanged : Hfs0Error::EntryTableReadFailed, 0};
        if (!source.isStable() || source.size() != sourceSize)
            return {Hfs0Error::SourceChanged, 0};
        if (!strings.empty() &&
            !source.readAt(stringTableOffset, strings.data(), strings.size()))
            return {(!source.isStable() || source.size() != sourceSize)
                ? Hfs0Error::SourceChanged : Hfs0Error::StringTableReadFailed, 0};
        if (!source.isStable() || source.size() != sourceSize)
            return {Hfs0Error::SourceChanged, 0};

        std::vector<PeanutsHfs0EntryFfi> validatedEntries(entryCount);
        PeanutsHfs0ResultFfi rustResult{};
        const int32_t status = peanuts_hfs0_validate_metadata(
            header.data(), header.size(),
            rawEntries.empty() ? nullptr : rawEntries.data(), rawEntries.size(),
            strings.empty() ? nullptr : strings.data(), strings.size(),
            dataRegionSize,
            validatedEntries.empty() ? nullptr : validatedEntries.data(),
            validatedEntries.size(),
            &rustResult);
        if (status != 0) {
            Hfs0Error error = Hfs0Error::MetadataOutOfBounds;
            switch (status) {
                case 1: error = Hfs0Error::MetadataOutOfBounds; break;
                case 2: error = Hfs0Error::HeaderTooSmall; break;
                case 3: error = Hfs0Error::InvalidMagic; break;
                case 4: error = Hfs0Error::EntryCountOutOfRange; break;
                case 5: error = Hfs0Error::StringTableTooLarge; break;
                case 6: error = Hfs0Error::MetadataOutOfBounds; break;
                case 7: error = Hfs0Error::InvalidNameOffset; break;
                case 8: error = Hfs0Error::UnterminatedName; break;
                case 9: error = Hfs0Error::EmptyName; break;
                case 10: error = Hfs0Error::InvalidName; break;
                case 11: error = Hfs0Error::DuplicateName; break;
                case 12: error = Hfs0Error::FileRangeOutOfBounds; break;
                case 13: error = Hfs0Error::HashedRangeExceedsEntry; break;
                case 14: error = Hfs0Error::OverlappingFileRanges; break;
                case 15: error = Hfs0Error::AllocationFailure; break;
                default: error = Hfs0Error::MetadataOutOfBounds; break;
            }
            return {error, rustResult.entry_index};
        }
        if (!source.isStable() || source.size() != sourceSize)
            return {Hfs0Error::SourceChanged, rustResult.entry_count};

        std::vector<Hfs0Entry> candidate;
        candidate.reserve(rustResult.entry_count);
        for (uint32_t index = 0; index < rustResult.entry_count; ++index) {
            const auto& entry = validatedEntries[index];
            const uint64_t nameEnd =
                static_cast<uint64_t>(entry.name_offset) + entry.name_length;
            if (nameEnd >= strings.size() || strings[nameEnd] != 0)
                return {Hfs0Error::InvalidName, index};

            Hfs0Entry parsed{};
            parsed.name.assign(
                strings.begin() + entry.name_offset,
                strings.begin() + static_cast<size_t>(nameEnd));
            parsed.offset = entry.file_offset;
            parsed.size = entry.file_size;
            parsed.hashedSize = entry.hashed_size;
            std::copy_n(entry.hash, parsed.hash.size(), parsed.hash.begin());
            candidate.push_back(std::move(parsed));
        }

        if (!source.isStable() || source.size() != sourceSize)
            return {Hfs0Error::SourceChanged, candidate.size()};

        entries_.swap(candidate);
        sourceSize_ = sourceSize;
        parsedSource_ = &source;
        dataRegionOffset_ = dataRegionOffset;
        dataRegionSize_ = dataRegionSize;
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
