#include "switch_cnmt_content_verifier.h"
#include "switch_hfs0_reader.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <cstring>
#include <string>
#include <utility>
#include <vector>

#include <vapours/crypto/crypto_sha256_generator.hpp>

using namespace peanuts::content;

namespace {

class MemorySource final : public ReadOnlyByteSource {
public:
    explicit MemorySource(std::vector<uint8_t> bytes)
        : bytes_(std::move(bytes)) {}

    uint64_t size() const override { return bytes_.size(); }

    bool isStable() const override { return stable_; }

    bool readAt(uint64_t offset, uint8_t* destination, size_t size) const override {
        if (!stable_ || (size != 0 && destination == nullptr) ||
            offset > bytes_.size() || size > bytes_.size() - offset) {
            return false;
        }
        if (size != 0)
            std::memcpy(destination, bytes_.data() + offset, size);
        if (invalidateAfterNextRead_) {
            invalidateAfterNextRead_ = false;
            stable_ = false;
        }
        return true;
    }

    void invalidate() const { stable_ = false; }
    void invalidateAfterNextRead() const { invalidateAfterNextRead_ = true; }

private:
    std::vector<uint8_t> bytes_;
    mutable bool stable_ = true;
    mutable bool invalidateAfterNextRead_ = false;
};

void put32(std::vector<uint8_t>& bytes, size_t offset, uint32_t value) {
    for (size_t i = 0; i < 4; ++i)
        bytes[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
}

void put64(std::vector<uint8_t>& bytes, size_t offset, uint64_t value) {
    for (size_t i = 0; i < 8; ++i)
        bytes[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
}

void hashBytes(const uint8_t* bytes, size_t size, uint8_t* output) {
    ams::crypto::Sha256Generator generator{};
    generator.Initialize();
    generator.Update(bytes, size);
    generator.GetHash(output, CnmtContentHashVerifier::kDigestBytes);
}

std::vector<uint8_t> makePfs0(
    const std::string& entryName, const std::vector<uint8_t>& content) {
    const size_t stringTableSize = entryName.size() + 1;
    const size_t dataOffset = static_cast<size_t>(Pfs0Archive::kHeaderSize +
        Pfs0Archive::kEntrySize + stringTableSize);
    std::vector<uint8_t> package(dataOffset + content.size(), 0);
    package[0] = 'P';
    package[1] = 'F';
    package[2] = 'S';
    package[3] = '0';
    put32(package, 4, 1);
    put32(package, 8, static_cast<uint32_t>(stringTableSize));
    put64(package, 0x10, 0);
    put64(package, 0x18, content.size());
    put32(package, 0x20, 0);
    std::memcpy(package.data() + 0x28, entryName.data(), entryName.size());
    std::memcpy(package.data() + dataOffset, content.data(), content.size());
    return package;
}

std::vector<uint8_t> makeHfs0(
    const std::string& entryName, const std::vector<uint8_t>& content) {
    const size_t stringTableSize = entryName.size() + 1;
    const size_t headerSize = Hfs0Archive::kHeaderSize +
        Hfs0Archive::kEntrySize + stringTableSize;
    std::vector<uint8_t> archive(headerSize + content.size(), 0);
    archive[0] = 'H';
    archive[1] = 'F';
    archive[2] = 'S';
    archive[3] = '0';
    put32(archive, 4, 1);
    put32(archive, 8, static_cast<uint32_t>(stringTableSize));
    put64(archive, 0x10, 0);
    put64(archive, 0x18, content.size());
    put32(archive, 0x20, 0);
    put32(archive, 0x24, static_cast<uint32_t>(content.size()));
    std::array<uint8_t, 32> entryHash{};
    hashBytes(content.data(), content.size(), entryHash.data());
    std::memcpy(archive.data() + 0x30, entryHash.data(), entryHash.size());
    std::memcpy(archive.data() + 0x50, entryName.data(), entryName.size());
    std::memcpy(archive.data() + headerSize, content.data(), content.size());
    return archive;
}

std::array<uint8_t, CnmtContentHashVerifier::kContentIdBytes>
makeFixtureContentId() {
    std::array<uint8_t, CnmtContentHashVerifier::kContentIdBytes> id{};
    for (size_t i = 0; i < id.size(); ++i)
        id[i] = static_cast<uint8_t>(0xA0u + i);
    return id;
}

std::vector<uint8_t> makeFixtureContent() {
    std::vector<uint8_t> content(8197);
    for (size_t i = 0; i < content.size(); ++i)
        content[i] = static_cast<uint8_t>((i * 29u + 17u) & 0xFFu);
    return content;
}

struct Fixture {
    std::array<uint8_t, CnmtContentHashVerifier::kContentIdBytes> contentId;
    std::vector<uint8_t> content;
    std::string entryName;
    MemorySource source;
    Pfs0Archive archive;
    CnmtContentRecord record{};

    Fixture()
        : contentId(makeFixtureContentId()),
          content(makeFixtureContent()),
          entryName(CnmtContentHashVerifier::makeNcaEntryName(contentId)),
          source(makePfs0(entryName, content)) {
        assert(archive.parse(source).ok());
        record.contentId = contentId;
        record.size = content.size();
        hashBytes(content.data(), content.size(), record.hash.data());
    }
};

void testVerifiesGenericPfs0NcaEntrySource() {
    Fixture fixture;
    Pfs0EntryByteSource entry(fixture.archive, fixture.source, fixture.entryName);
    assert(entry.isValid());
    const auto result = CnmtContentHashVerifier::verifyEntry(
        entry, fixture.record, 193);
    assert(result.ok());
    assert(result.bytesHashed == fixture.content.size());
}

void testVerifiesGenericHfs0NcaEntrySource() {
    Fixture fixture;
    const auto bytes = makeHfs0(fixture.entryName, fixture.content);
    MemorySource source(bytes);
    Hfs0Archive archive;
    assert(archive.parse(source).ok());
    assert(archive.verifyEntryHash(source, fixture.entryName).ok());

    Hfs0EntryByteSource entry(archive, source, fixture.entryName);
    assert(entry.isValid());
    const auto result = CnmtContentHashVerifier::verifyEntry(
        entry, fixture.record, 257);
    assert(result.ok());
    assert(result.bytesHashed == fixture.content.size());
}

void testVerifiesGenericNcaEntrySource() {
    Fixture fixture;
    MemorySource entry(fixture.content);
    const auto result = CnmtContentHashVerifier::verifyEntry(
        entry, fixture.record, 333);
    assert(result.ok());
    assert(result.bytesHashed == fixture.content.size());
}

void testGenericVerifierRejectsDigestSizeAndChunkErrors() {
    Fixture fixture;
    MemorySource entry(fixture.content);

    auto corruptDigest = fixture.record;
    corruptDigest.hash[3] ^= 0x01;
    auto result = CnmtContentHashVerifier::verifyEntry(
        entry, corruptDigest, 1024);
    assert(result.error == CnmtContentVerificationError::DigestMismatch);
    assert(result.bytesHashed == fixture.content.size());

    auto wrongSize = fixture.record;
    ++wrongSize.size;
    result = CnmtContentHashVerifier::verifyEntry(entry, wrongSize);
    assert(result.error == CnmtContentVerificationError::ContentSizeMismatch);
    assert(result.bytesHashed == 0);

    result = CnmtContentHashVerifier::verifyEntry(entry, fixture.record, 0);
    assert(result.error == CnmtContentVerificationError::InvalidChunkSize);
    result = CnmtContentHashVerifier::verifyEntry(
        entry, fixture.record, CnmtContentHashVerifier::kMaximumChunkBytes + 1);
    assert(result.error == CnmtContentVerificationError::InvalidChunkSize);
}

void testGenericVerifierDetectsSourceChangeDuringRead() {
    Fixture fixture;
    MemorySource entry(fixture.content);
    entry.invalidateAfterNextRead();
    const auto result = CnmtContentHashVerifier::verifyEntry(
        entry, fixture.record, 1024);
    assert(result.error == CnmtContentVerificationError::SourceChanged);
    assert(result.bytesHashed == 0);
}

void testUsesAtmosphereContentIdNameConvention() {
    std::array<uint8_t, 16> id{};
    for (size_t i = 0; i < id.size(); ++i)
        id[i] = static_cast<uint8_t>(i);
    assert(CnmtContentHashVerifier::makeNcaEntryName(id) ==
           "000102030405060708090a0b0c0d0e0f.nca");
}


struct CancelAfterFirstChunk {
    uint64_t callbackCount = 0;
    uint64_t lastBytes = 0;
};

bool cancelAfterFirstChunk(void* context, uint64_t bytesHashed) {
    auto* state = static_cast<CancelAfterFirstChunk*>(context);
    ++state->callbackCount;
    state->lastBytes = bytesHashed;
    return false;
}

void testGenericVerifierReportsProgressAndHonorsCancellation() {
    Fixture fixture;
    MemorySource entry(fixture.content);
    CancelAfterFirstChunk state{};
    const auto result = CnmtContentHashVerifier::verifyEntry(
        entry, fixture.record, 1024, cancelAfterFirstChunk, &state);
    assert(result.error == CnmtContentVerificationError::Cancelled);
    assert(state.callbackCount == 1);
    assert(state.lastBytes == 1024);
    assert(result.bytesHashed == 1024);
}

void testVerifiesContentAcrossMultipleBoundedChunks() {
    Fixture fixture;
    const auto result = CnmtContentHashVerifier::verifyRecord(
        fixture.archive, fixture.source, fixture.record, 333);
    assert(result.ok());
    assert(result.bytesHashed == fixture.content.size());
}

void testRejectsDigestAndSizeMismatches() {
    Fixture fixture;
    auto corruptDigest = fixture.record;
    corruptDigest.hash[7] ^= 0x80;
    auto result = CnmtContentHashVerifier::verifyRecord(
        fixture.archive, fixture.source, corruptDigest, 512);
    assert(result.error == CnmtContentVerificationError::DigestMismatch);
    assert(result.bytesHashed == fixture.content.size());

    auto wrongSize = fixture.record;
    ++wrongSize.size;
    result = CnmtContentHashVerifier::verifyRecord(
        fixture.archive, fixture.source, wrongSize);
    assert(result.error == CnmtContentVerificationError::ContentSizeMismatch);
    assert(result.bytesHashed == 0);
}

void testRejectsMissingAndInvalidRecords() {
    Fixture fixture;
    auto missing = fixture.record;
    missing.contentId[0] ^= 0x01;
    auto result = CnmtContentHashVerifier::verifyRecord(
        fixture.archive, fixture.source, missing);
    assert(result.error == CnmtContentVerificationError::ContentNotFound);

    auto zeroSize = fixture.record;
    zeroSize.size = 0;
    result = CnmtContentHashVerifier::verifyRecord(
        fixture.archive, fixture.source, zeroSize);
    assert(result.error == CnmtContentVerificationError::InvalidRecordSize);

    auto oversized = fixture.record;
    oversized.size = 0x10000000000ull; // One byte beyond the CNMT u40 range.
    result = CnmtContentHashVerifier::verifyRecord(
        fixture.archive, fixture.source, oversized);
    assert(result.error == CnmtContentVerificationError::InvalidRecordSize);

    result = CnmtContentHashVerifier::verifyRecord(
        fixture.archive, fixture.source, fixture.record, 0);
    assert(result.error == CnmtContentVerificationError::InvalidChunkSize);
}

void testRejectsWrongOrChangedPackageSource() {
    Fixture fixture;
    MemorySource other(std::vector<uint8_t>(fixture.source.size(), 0));
    auto result = CnmtContentHashVerifier::verifyRecord(
        fixture.archive, other, fixture.record);
    assert(result.error == CnmtContentVerificationError::WrongArchiveSource);

    fixture.source.invalidate();
    result = CnmtContentHashVerifier::verifyRecord(
        fixture.archive, fixture.source, fixture.record);
    assert(result.error == CnmtContentVerificationError::SourceChanged);
}

void testDetectsSourceChangeDuringStream() {
    Fixture fixture;
    fixture.source.invalidateAfterNextRead();
    const auto result = CnmtContentHashVerifier::verifyRecord(
        fixture.archive, fixture.source, fixture.record, 1024);
    assert(result.error == CnmtContentVerificationError::SourceChanged);
    assert(result.bytesHashed == 0);
}

} // namespace

int main() {
    testUsesAtmosphereContentIdNameConvention();
    testVerifiesGenericNcaEntrySource();
    testVerifiesGenericPfs0NcaEntrySource();
    testVerifiesGenericHfs0NcaEntrySource();
    testGenericVerifierRejectsDigestSizeAndChunkErrors();
    testGenericVerifierDetectsSourceChangeDuringRead();
    testGenericVerifierReportsProgressAndHonorsCancellation();
    testVerifiesContentAcrossMultipleBoundedChunks();
    testRejectsDigestAndSizeMismatches();
    testRejectsMissingAndInvalidRecords();
    testRejectsWrongOrChangedPackageSource();
    testDetectsSourceChangeDuringStream();
    return 0;
}
