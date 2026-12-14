#include "switch_pfs0_reader.h"

#include <algorithm>
#include <array>
#include <cassert>
#include <cstdint>
#include <cstring>
#include <limits>
#include <string>
#include <utility>
#include <vector>

using peanuts::content::Pfs0Archive;
using peanuts::content::Pfs0Error;
using peanuts::content::ReadOnlyByteSource;

namespace {

class MemorySource final : public ReadOnlyByteSource {
public:
    explicit MemorySource(std::vector<uint8_t> bytes)
        : bytes_(std::move(bytes)) {}

    uint64_t size() const override { return bytes_.size(); }

    bool readAt(uint64_t offset, uint8_t* destination, size_t size) const override {
        if (failReads_ || (size != 0 && destination == nullptr) ||
            offset > bytes_.size() || size > bytes_.size() - static_cast<size_t>(offset))
            return false;
        if (size != 0)
            std::copy_n(bytes_.data() + static_cast<size_t>(offset), size, destination);
        return true;
    }

    void failReads(bool value) { failReads_ = value; }
    std::vector<uint8_t>& bytes() { return bytes_; }

private:
    std::vector<uint8_t> bytes_;
    bool failReads_ = false;
};


class LateSizeChangeSource final : public ReadOnlyByteSource {
public:
    LateSizeChangeSource(std::vector<uint8_t> bytes, uint64_t triggerOffset)
        : bytes_(std::move(bytes)), triggerOffset_(triggerOffset) {}

    uint64_t size() const override {
        if (!armed_) return bytes_.size();
        const size_t query = sizeQueriesAfterTrigger_++;
        return bytes_.size() + (query == 0 ? 0u : 1u);
    }

    bool readAt(uint64_t offset, uint8_t* destination, size_t byteCount) const override {
        if ((byteCount != 0 && destination == nullptr) || offset > bytes_.size() ||
            byteCount > bytes_.size() - static_cast<size_t>(offset))
            return false;
        if (byteCount != 0)
            std::copy_n(bytes_.data() + static_cast<size_t>(offset), byteCount, destination);
        if (offset >= triggerOffset_) {
            armed_ = true;
            sizeQueriesAfterTrigger_ = 0;
        }
        return true;
    }

private:
    std::vector<uint8_t> bytes_;
    uint64_t triggerOffset_ = 0;
    mutable bool armed_ = false;
    mutable size_t sizeQueriesAfterTrigger_ = 0;
};

struct RawEntry {
    uint64_t offset;
    uint64_t size;
    uint32_t nameOffset;
};

void writeU32(std::vector<uint8_t>& out, size_t offset, uint32_t value) {
    out[offset] = static_cast<uint8_t>(value);
    out[offset + 1] = static_cast<uint8_t>(value >> 8u);
    out[offset + 2] = static_cast<uint8_t>(value >> 16u);
    out[offset + 3] = static_cast<uint8_t>(value >> 24u);
}

void writeU64(std::vector<uint8_t>& out, size_t offset, uint64_t value) {
    writeU32(out, offset, static_cast<uint32_t>(value));
    writeU32(out, offset + 4, static_cast<uint32_t>(value >> 32u));
}

std::vector<uint8_t> makeArchive(const std::vector<RawEntry>& entries,
                                 const std::vector<uint8_t>& strings,
                                 const std::vector<uint8_t>& data) {
    const size_t headerSize = static_cast<size_t>(Pfs0Archive::kHeaderSize);
    const size_t entrySize = static_cast<size_t>(Pfs0Archive::kEntrySize);
    std::vector<uint8_t> out(
        headerSize + entries.size() * entrySize + strings.size() + data.size(), 0);
    out[0] = 'P'; out[1] = 'F'; out[2] = 'S'; out[3] = '0';
    writeU32(out, 4, static_cast<uint32_t>(entries.size()));
    writeU32(out, 8, static_cast<uint32_t>(strings.size()));
    for (size_t i = 0; i < entries.size(); ++i) {
        const size_t base = headerSize + i * entrySize;
        writeU64(out, base, entries[i].offset);
        writeU64(out, base + 8, entries[i].size);
        writeU32(out, base + 16, entries[i].nameOffset);
    }
    const size_t stringOffset = headerSize + entries.size() * entrySize;
    std::copy(strings.begin(), strings.end(), out.begin() + stringOffset);
    std::copy(data.begin(), data.end(), out.begin() + stringOffset + strings.size());
    return out;
}

MemorySource validSource() {
    const std::vector<uint8_t> strings{
        'a','.','n','c','a',0, 'b','.','n','c','a',0
    };
    const std::vector<uint8_t> data{0x10,0x11,0x12,0x20,0x21};
    return MemorySource(makeArchive(
        {{0,3,0},{3,2,6}}, strings, data));
}

void expectError(const std::vector<uint8_t>& bytes, Pfs0Error expected) {
    MemorySource source(bytes);
    Pfs0Archive archive;
    const auto result = archive.parse(source);
    assert(!result.ok());
    assert(result.error == expected);
    assert(!archive.isParsed());
    assert(archive.entries().empty());
}

void testValidReadOnlyParsingAndEntryRead() {
    auto source = validSource();
    Pfs0Archive archive;
    const auto result = archive.parse(source);
    assert(result.ok());
    assert(result.entryCount == 2);
    assert(archive.isParsed());
    assert(archive.dataRegionOffset() == 0x10 + 2 * 0x18 + 12);
    assert(archive.dataRegionSize() == 5);
    const auto* first = archive.findEntry("a.nca");
    const auto* second = archive.findEntry("b.nca");
    assert(first && first->offset == 0 && first->size == 3);
    assert(second && second->offset == 3 && second->size == 2);
    assert(archive.findEntry("missing.nca") == nullptr);

    std::vector<uint8_t> output{0xAA,0xBB};
    assert(archive.readEntry(source, "b.nca", output) == Pfs0Error::None);
    assert((output == std::vector<uint8_t>{0x20,0x21}));
    assert(archive.readEntry(source, "empty.nca", output) == Pfs0Error::EntryNotFound);
    assert((output == std::vector<uint8_t>{0x20,0x21}));
}

void testPfs0EntryByteSourceBoundsAndSourceLifecycle() {
    auto source = validSource();
    Pfs0Archive archive;
    assert(archive.parse(source).ok());

    peanuts::content::Pfs0EntryByteSource first(archive, source, "a.nca");
    assert(first.isValid());
    assert(first.size() == 3);

    std::array<uint8_t, 2> bytes{};
    assert(first.readAt(1, bytes.data(), bytes.size()));
    assert((bytes == std::array<uint8_t, 2>{0x11, 0x12}));
    assert(!first.readAt(2, bytes.data(), bytes.size()));
    assert(first.readAt(3, nullptr, 0));

    peanuts::content::Pfs0EntryByteSource missing(archive, source, "missing.nca");
    assert(!missing.isValid());
    assert(missing.size() == 0);
    assert(!missing.readAt(0, bytes.data(), 1));

    // The view is non-owning and must fail closed when its parent NSP changes
    // size, instead of reading from a stale entry offset.
    source.bytes().push_back(0xFF);
    assert(!first.isValid());
    assert(first.size() == 0);
    assert(!first.readAt(0, bytes.data(), 1));
}

void testArchiveRejectsSameSizeSourceSubstitution() {
    auto original = validSource();
    Pfs0Archive archive;
    assert(archive.parse(original).ok());

    auto replacement = validSource();
    replacement.bytes()[0] = 'X'; // Same length, different invalid package.
    assert(replacement.size() == original.size());
    assert(archive.parse(replacement).error == Pfs0Error::InvalidMagic);

    // The prior metadata remains committed, but it cannot be applied to a
    // different same-sized source after a failed re-parse.
    assert(archive.isParsed());
    assert(archive.findEntry("a.nca") != nullptr);
    std::vector<uint8_t> output{0x7A};
    assert(archive.readEntry(replacement, "a.nca", output) ==
           Pfs0Error::SourceChanged);
    assert((output == std::vector<uint8_t>{0x7A}));

    bool replacementVisitorCalled = false;
    assert(archive.forEachEntryChunk(
        replacement, "a.nca",
        [&replacementVisitorCalled](const uint8_t*, size_t, uint64_t) {
            replacementVisitorCalled = true;
            return true;
        }) == Pfs0Error::SourceChanged);
    assert(!replacementVisitorCalled);

    peanuts::content::Pfs0EntryByteSource wrongSource(
        archive, replacement, "a.nca");
    assert(!wrongSource.isValid());
    assert(wrongSource.size() == 0);

    // The original source is still the source that produced this metadata.
    assert(archive.readEntry(original, "a.nca", output) == Pfs0Error::None);
    assert((output == std::vector<uint8_t>{0x10, 0x11, 0x12}));
}


void testLateSourceChangeBeforeCommitPreservesPreviousArchive() {
    Pfs0Archive archive;
    auto original = validSource();
    assert(archive.parse(original).ok());
    assert(archive.isSource(original));

    auto candidateBytes = validSource();
    // The fixture reports its original size for the immediate post-string-table
    // read check, then changes size at the final pre-commit check.
    LateSizeChangeSource changing(candidateBytes.bytes(), 0x28);
    const auto parsed = archive.parse(changing);
    assert(parsed.error == Pfs0Error::SourceChanged);
    assert(archive.isParsed());
    assert(archive.isSource(original));
    assert(archive.findEntry("a.nca") != nullptr);
}

void testEmptyArchive() {
    MemorySource source(makeArchive({}, {}, {}));
    Pfs0Archive archive;
    const auto result = archive.parse(source);
    assert(result.ok() && result.entryCount == 0);
    assert(archive.isParsed());
    assert(archive.dataRegionSize() == 0);
}

void testHeaderAndMetadataBounds() {
    expectError(std::vector<uint8_t>(15, 0), Pfs0Error::HeaderTooSmall);
    auto badMagic = makeArchive({}, {}, {});
    badMagic[0] = 'X';
    expectError(badMagic, Pfs0Error::InvalidMagic);

    auto tooMany = makeArchive({}, {}, {});
    writeU32(tooMany, 4, Pfs0Archive::kMaximumEntryCount + 1);
    expectError(tooMany, Pfs0Error::EntryCountOutOfRange);

    auto tooLargeStrings = makeArchive({}, {}, {});
    writeU32(tooLargeStrings, 8, Pfs0Archive::kMaximumStringTableSize + 1);
    expectError(tooLargeStrings, Pfs0Error::StringTableTooLarge);

    auto truncatedEntryTable = makeArchive({}, {}, {});
    writeU32(truncatedEntryTable, 4, 1);
    expectError(truncatedEntryTable, Pfs0Error::MetadataOutOfBounds);

    auto truncatedStringTable = makeArchive({}, {}, {});
    writeU32(truncatedStringTable, 8, 4);
    expectError(truncatedStringTable, Pfs0Error::MetadataOutOfBounds);
}

void testReadFailuresAndTransactionalParse() {
    auto source = validSource();
    Pfs0Archive archive;
    assert(archive.parse(source).ok());

    // A failed re-parse must preserve the previously committed archive.
    MemorySource invalid(std::vector<uint8_t>(8, 0));
    assert(archive.parse(invalid).error == Pfs0Error::HeaderTooSmall);
    assert(archive.findEntry("a.nca") != nullptr);

    auto failingHeader = validSource();
    failingHeader.failReads(true);
    Pfs0Archive empty;
    assert(empty.parse(failingHeader).error == Pfs0Error::HeaderReadFailed);

    auto failingEntry = validSource();
    assert(archive.parse(failingEntry).ok());
    failingEntry.failReads(true);
    std::vector<uint8_t> output{1,2,3};
    assert(archive.readEntry(failingEntry, "a.nca", output) == Pfs0Error::FileReadFailed);
    assert((output == std::vector<uint8_t>{1,2,3}));

    auto changedSource = validSource();
    assert(archive.parse(changedSource).ok());
    assert(archive.readEntry(changedSource, "a.nca", output) == Pfs0Error::None);
    changedSource.bytes().push_back(0);
    assert(archive.readEntry(changedSource, "a.nca", output) == Pfs0Error::SourceChanged);
}

void testNamesAndRangesAreValidated() {
    const std::vector<uint8_t> oneName{'x','.','n','c','a',0};
    expectError(makeArchive({{0,1,99}}, oneName, {0}), Pfs0Error::InvalidNameOffset);
    expectError(makeArchive({{0,1,0}}, {'x','.','n','c','a'}, {0}),
                Pfs0Error::UnterminatedName);
    expectError(makeArchive({{0,1,0}}, {0}, {0}), Pfs0Error::EmptyName);
    expectError(makeArchive({{0,1,0}}, {'.','.','/','x',0}, {0}),
                Pfs0Error::InvalidName);
    expectError(makeArchive({{0,1,0},{1,1,0}}, oneName, {0,1}),
                Pfs0Error::DuplicateName);
    expectError(makeArchive({{2,2,0}}, oneName, {0,1,2}),
                Pfs0Error::FileRangeOutOfBounds);
    expectError(makeArchive({{0,2,0},{1,2,0}}, oneName, {0,1,2}),
                Pfs0Error::DuplicateName);
    const std::vector<uint8_t> twoNames{'a',0,'b',0};
    expectError(makeArchive({{0,2,0},{1,2,2}}, twoNames, {0,1,2}),
                Pfs0Error::OverlappingFileRanges);
    expectError(makeArchive({{0,1,0}}, {'a','\\','b',0}, {0}),
                Pfs0Error::InvalidName);
}

void testZeroLengthFilesMayShareOffsets() {
    const std::vector<uint8_t> strings{'a',0,'b',0};
    MemorySource source(makeArchive({{0,0,0},{0,0,2}}, strings, {}));
    Pfs0Archive archive;
    assert(archive.parse(source).ok());
    std::vector<uint8_t> output{9};
    assert(archive.readEntry(source, "a", output) == Pfs0Error::None);
    assert(output.empty());
}

} // namespace

int main() {
    testValidReadOnlyParsingAndEntryRead();
    testPfs0EntryByteSourceBoundsAndSourceLifecycle();
    testArchiveRejectsSameSizeSourceSubstitution();
    testLateSourceChangeBeforeCommitPreservesPreviousArchive();
    testEmptyArchive();
    testHeaderAndMetadataBounds();
    testReadFailuresAndTransactionalParse();
    testNamesAndRangesAreValidated();
    testZeroLengthFilesMayShareOffsets();
    return 0;
}
