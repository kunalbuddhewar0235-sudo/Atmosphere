#include "switch_pfs0_reader.h"

#include <algorithm>
#include <cassert>
#include <cstdint>
#include <cstring>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>

namespace {
// A deterministic source that changes its reported length immediately
// after a selected successful read. This exercises TOCTOU checks without
// timing-dependent background threads or platform-specific file operations.
class MutatingSource final : public peanuts::content::ReadOnlyByteSource {
public:
    MutatingSource(std::vector<uint8_t> bytes, size_t mutateAfterRead,
                   size_t newSize)
        : bytes_(std::move(bytes)), mutateAfterRead_(mutateAfterRead),
          newSize_(newSize) {}

    uint64_t size() const override { return bytes_.size(); }

    bool readAt(uint64_t offset, uint8_t* destination, size_t size) const override {
        if ((size != 0 && destination == nullptr) || offset > bytes_.size() ||
            static_cast<uint64_t>(size) > bytes_.size() - offset)
            return false;
        if (size != 0)
            std::copy_n(bytes_.data() + static_cast<size_t>(offset), size,
                        destination);
        ++readCount_;
        if (readCount_ == mutateAfterRead_)
            bytes_.resize(newSize_);
        return true;
    }

private:
    mutable std::vector<uint8_t> bytes_;
    const size_t mutateAfterRead_;
    const size_t newSize_;
    mutable size_t readCount_ = 0;
};

class MemorySource final : public peanuts::content::ReadOnlyByteSource {
public:
    explicit MemorySource(std::vector<uint8_t> bytes) : bytes_(std::move(bytes)) {}
    uint64_t size() const override { return bytes_.size(); }
    bool readAt(uint64_t offset, uint8_t* destination, size_t size) const override {
        largestRead_ = std::max(largestRead_, size);
        if ((size != 0 && destination == nullptr) || offset > bytes_.size() ||
            static_cast<uint64_t>(size) > bytes_.size() - offset) return false;
        if (size != 0)
            std::copy_n(bytes_.data() + static_cast<size_t>(offset), size, destination);
        return true;
    }
    size_t largestRead() const { return largestRead_; }
    void resize(size_t size) { bytes_.resize(size); }
private:
    std::vector<uint8_t> bytes_;
    mutable size_t largestRead_ = 0;
};

void put32(std::vector<uint8_t>& b, size_t o, uint32_t v) {
    for (size_t i=0;i<4;++i) b[o+i]=static_cast<uint8_t>(v>>(i*8u));
}
void put64(std::vector<uint8_t>& b, size_t o, uint64_t v) {
    put32(b,o,static_cast<uint32_t>(v));
    put32(b,o+4,static_cast<uint32_t>(v>>32u));
}
std::vector<uint8_t> makeArchive(size_t payloadSize) {
    const std::string name="large.nca";
    const size_t dataOffset=0x10+0x18+name.size()+1;
    std::vector<uint8_t> bytes(dataOffset+payloadSize,0);
    bytes[0]='P';bytes[1]='F';bytes[2]='S';bytes[3]='0';
    put32(bytes,4,1);
    put32(bytes,8,static_cast<uint32_t>(name.size()+1));
    put64(bytes,0x10,0);
    put64(bytes,0x18,payloadSize);
    put32(bytes,0x20,0);
    std::memcpy(bytes.data()+0x28,name.c_str(),name.size()+1);
    for(size_t i=0;i<payloadSize;++i) bytes[dataOffset+i]=static_cast<uint8_t>(i*31u+7u);
    return bytes;
}

void testStreamsLargeEntryInBoundedChunks() {
    constexpr size_t payloadSize=2u*1024u*1024u+123u;
    constexpr size_t chunkSize=256u*1024u;
    MemorySource source(makeArchive(payloadSize));
    peanuts::content::Pfs0Archive archive;
    assert(archive.parse(source).ok());
    size_t chunks=0;
    uint64_t nextOffset=0;
    uint64_t checksum=0;
    const auto result=archive.forEachEntryChunk(
        source,"large.nca",
        [&](const uint8_t* bytes,size_t size,uint64_t offset) {
            assert(bytes!=nullptr && size>0 && size<=chunkSize);
            assert(offset==nextOffset);
            for(size_t i=0;i<size;++i) {
                const uint64_t absolute=offset+i;
                assert(bytes[i]==static_cast<uint8_t>(absolute*31u+7u));
                checksum+=bytes[i];
            }
            nextOffset+=size;
            ++chunks;
            return true;
        },chunkSize);
    assert(result==peanuts::content::Pfs0Error::None);
    assert(nextOffset==payloadSize);
    assert(chunks==9);
    assert(checksum>0);
    assert(source.largestRead()<=chunkSize);
}

void testSourceTruncationAbortsBetweenChunks() {
    constexpr size_t payloadSize=700000;
    constexpr size_t chunkSize=64u*1024u;
    MemorySource source(makeArchive(payloadSize));
    peanuts::content::Pfs0Archive archive;
    assert(archive.parse(source).ok());
    size_t calls=0;
    const auto result=archive.forEachEntryChunk(
        source,"large.nca",
        [&](const uint8_t*,size_t size,uint64_t offset) {
            assert(offset==0 && size==chunkSize);
            ++calls;
            source.resize(static_cast<size_t>(archive.dataRegionOffset())+chunkSize/2);
            return true;
        },chunkSize);
    assert(result==peanuts::content::Pfs0Error::SourceChanged);
    assert(calls==1);
}

void testVisitorMayReparseArchiveWithoutInvalidatingActiveStream() {
    constexpr size_t payloadSize = 700000;
    constexpr size_t chunkSize = 64u * 1024u;
    MemorySource source(makeArchive(payloadSize));
    peanuts::content::Pfs0Archive archive;
    assert(archive.parse(source).ok());

    auto replacementBytes = makeArchive(payloadSize);
    put64(replacementBytes, 0x10, 4);
    put64(replacementBytes, 0x18, payloadSize - 4);
    MemorySource replacement(std::move(replacementBytes));

    bool reparsed = false;
    size_t chunks = 0;
    uint64_t nextOffset = 0;
    const auto result = archive.forEachEntryChunk(
        source, "large.nca",
        [&](const uint8_t* bytes, size_t size, uint64_t offset) {
            assert(offset == nextOffset);
            for (size_t i = 0; i < size; ++i)
                assert(bytes[i] == static_cast<uint8_t>((offset + i) * 31u + 7u));
            nextOffset += size;
            ++chunks;
            if (!reparsed) {
                reparsed = true;
                assert(archive.parse(replacement).ok());
            }
            return true;
        }, chunkSize);

    assert(result == peanuts::content::Pfs0Error::None);
    assert(reparsed && chunks > 1 && nextOffset == payloadSize);
    const auto* current = archive.findEntry("large.nca");
    assert(current != nullptr && current->offset == 4);
    assert(current->size == payloadSize - 4);
}

void testSourceChangeDuringMetadataParseAborts() {
    const auto bytes = makeArchive(700000);
    // PFS0 parsing reads the header, entry table and string table in that
    // order. Mutate after the string-table read has succeeded.
    MutatingSource source(bytes, 3, bytes.size() - 1);
    peanuts::content::Pfs0Archive archive;
    const auto result = archive.parse(source);
    assert(result.error == peanuts::content::Pfs0Error::SourceChanged);
    assert(!archive.isParsed());
    assert(archive.entries().empty());
}

void testSourceChangeDuringReadEntryAborts() {
    const auto bytes = makeArchive(700000);
    MemorySource stableSource(bytes);
    peanuts::content::Pfs0Archive archive;
    assert(archive.parse(stableSource).ok());

    // The read itself succeeds against the original bytes, but the source
    // shrinks before readEntry can publish its temporary buffer.
    MutatingSource changingSource(bytes, 1, bytes.size() - 1);
    std::vector<uint8_t> output{0xDE, 0xAD, 0xBE, 0xEF};
    const auto result = archive.readEntry(
        changingSource, "large.nca", output, 1024u * 1024u);
    assert(result == peanuts::content::Pfs0Error::SourceChanged);
    assert(output == std::vector<uint8_t>({0xDE, 0xAD, 0xBE, 0xEF}));
}

void testVisitorFailuresAndInvalidInputs() {
    MemorySource source(makeArchive(700000));
    peanuts::content::Pfs0Archive archive;
    assert(archive.parse(source).ok());
    using Error=peanuts::content::Pfs0Error;
    auto accept=[](const uint8_t*,size_t,uint64_t){return true;};
    assert(archive.forEachEntryChunk(source,"large.nca",accept,0)==Error::InvalidChunkSize);
    assert(archive.forEachEntryChunk(source,"large.nca",accept,
        peanuts::content::Pfs0Archive::kMaximumChunkBytes+1)==Error::InvalidChunkSize);
    peanuts::content::Pfs0Archive::EntryChunkVisitor emptyVisitor;
    assert(archive.forEachEntryChunk(source,"large.nca",emptyVisitor)==Error::InvalidVisitor);
    assert(archive.forEachEntryChunk(source,"missing.nca",accept)==Error::EntryNotFound);

    size_t calls=0;
    assert(archive.forEachEntryChunk(source,"large.nca",
        [&](const uint8_t*,size_t,uint64_t){return ++calls<2;},64u*1024u)==Error::VisitorRejected);
    assert(calls==2);
    calls=0;
    assert(archive.forEachEntryChunk(source,"large.nca",
        [&](const uint8_t*,size_t,uint64_t)->bool {
            ++calls;
            if(calls==2) throw std::runtime_error("sink failed");
            return true;
        },64u*1024u)==Error::VisitorException);
    assert(calls==2);
}
}

int main() {
    testStreamsLargeEntryInBoundedChunks();
    testVisitorFailuresAndInvalidInputs();
    testSourceTruncationAbortsBetweenChunks();
    testVisitorMayReparseArchiveWithoutInvalidatingActiveStream();
    testSourceChangeDuringMetadataParseAborts();
    testSourceChangeDuringReadEntryAborts();
    return 0;
}
