#include "switch_hfs0_reader.h"
#include "switch_xci_reader.h"
#include "switch_package_nca_source.h"

#include <algorithm>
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
    explicit MemorySource(std::vector<uint8_t> bytes) : bytes_(std::move(bytes)) {}
    uint64_t size() const override { return bytes_.size(); }
    bool isStable() const override { return stable_; }
    bool readAt(uint64_t offset, uint8_t* destination, size_t count) const override {
        if (!stable_ || (count != 0 && destination == nullptr) ||
            offset > bytes_.size() || count > bytes_.size() - static_cast<size_t>(offset))
            return false;
        if (count != 0)
            std::copy_n(bytes_.data() + static_cast<size_t>(offset), count, destination);
        return true;
    }
    std::vector<uint8_t>& bytes() { return bytes_; }
    void invalidate() { stable_ = false; }
private:
    std::vector<uint8_t> bytes_;
    bool stable_ = true;
};

void put32(std::vector<uint8_t>& out, size_t offset, uint32_t value) {
    for (size_t i = 0; i < 4; ++i)
        out[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
}
void put64(std::vector<uint8_t>& out, size_t offset, uint64_t value) {
    for (size_t i = 0; i < 8; ++i)
        out[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
}
std::array<uint8_t, 32> sha256(const uint8_t* bytes, size_t size) {
    std::array<uint8_t, 32> digest{};
    ams::crypto::Sha256Generator generator{};
    generator.Initialize();
    generator.Update(bytes, size);
    generator.GetHash(digest.data(), digest.size());
    return digest;
}
struct FileFixture {
    std::string name;
    std::vector<uint8_t> bytes;
    uint32_t hashedSize = 0;
};
struct BuiltHfs0 {
    std::vector<uint8_t> bytes;
    size_t headerSize = 0;
};
BuiltHfs0 makeHfs0(const std::vector<FileFixture>& files) {
    std::vector<uint8_t> strings;
    for (const auto& file : files) {
        strings.insert(strings.end(), file.name.begin(), file.name.end());
        strings.push_back(0);
    }
    const size_t headerSize = 0x10 + files.size() * 0x40 + strings.size();
    size_t dataSize = 0;
    for (const auto& file : files) dataSize += file.bytes.size();
    std::vector<uint8_t> out(headerSize + dataSize, 0);
    out[0] = 'H'; out[1] = 'F'; out[2] = 'S'; out[3] = '0';
    put32(out, 4, static_cast<uint32_t>(files.size()));
    put32(out, 8, static_cast<uint32_t>(strings.size()));
    size_t nameOffset = 0;
    size_t dataOffset = 0;
    for (size_t i = 0; i < files.size(); ++i) {
        const auto& file = files[i];
        const size_t record = 0x10 + i * 0x40;
        put64(out, record, dataOffset);
        put64(out, record + 8, file.bytes.size());
        put32(out, record + 0x10, static_cast<uint32_t>(nameOffset));
        put32(out, record + 0x14, file.hashedSize);
        const auto digest = sha256(file.bytes.data(), file.hashedSize);
        std::copy(digest.begin(), digest.end(), out.begin() + record + 0x20);
        if (!file.bytes.empty())
            std::copy(file.bytes.begin(), file.bytes.end(), out.begin() + headerSize + dataOffset);
        nameOffset += file.name.size() + 1;
        dataOffset += file.bytes.size();
    }
    std::copy(strings.begin(), strings.end(), out.begin() + 0x10 + files.size() * 0x40);
    return {std::move(out), headerSize};
}

std::vector<uint8_t> makeXci(const BuiltHfs0& root) {
    std::vector<uint8_t> xci(0x10000 + root.bytes.size(), 0);
    constexpr size_t card = 0x1000;
    xci[card + 0x100] = 'H';
    xci[card + 0x101] = 'E';
    xci[card + 0x102] = 'A';
    xci[card + 0x103] = 'D';
    for (size_t i = 0; i < 8; ++i)
        xci[card + 0x110 + i] = static_cast<uint8_t>(0xA0u + i);
    put64(xci, card + 0x130, 0x80);
    put64(xci, card + 0x138, root.headerSize);
    const auto headerHash = sha256(root.bytes.data(), root.headerSize);
    std::copy(headerHash.begin(), headerHash.end(), xci.begin() + card + 0x140);
    std::copy(root.bytes.begin(), root.bytes.end(), xci.begin() + 0x10000);
    return xci;
}

BuiltHfs0 makeValidSecurePartition() {
    std::vector<uint8_t> nca(0x200);
    for (size_t i = 0; i < nca.size(); ++i)
        nca[i] = static_cast<uint8_t>((i * 13u + 9u) & 0xFFu);
    return makeHfs0({{"0102030405060708090a0b0c0d0e0f10.nca", nca, 0x200}});
}

BuiltHfs0 makeValidRoot(const BuiltHfs0& secure) {
    return makeHfs0({{"secure", secure.bytes, static_cast<uint32_t>(secure.headerSize)}});
}

void testHfs0ParseAndVerifyHash() {
    std::vector<uint8_t> data(0x200);
    for (size_t i = 0; i < data.size(); ++i) data[i] = static_cast<uint8_t>(i);
    const auto built = makeHfs0({{"sample.nca", data, 0x200}});
    MemorySource source(built.bytes);
    Hfs0Archive archive;
    const auto parsed = archive.parse(source);
    assert(parsed.ok() && parsed.entryCount == 1);
    assert(archive.dataRegionOffset() == built.headerSize);
    const auto* entry = archive.findEntry("sample.nca");
    assert(entry && entry->size == 0x200 && entry->hashedSize == 0x200);
    const auto verified = archive.verifyEntryHash(source, "sample.nca", 37);
    assert(verified.ok() && verified.bytesHashed == 0x200);

    Hfs0EntryByteSource view(archive, source, "sample.nca");
    assert(view.isValid() && view.size() == data.size());
    std::array<uint8_t, 8> copied{};
    assert(view.readAt(17, copied.data(), copied.size()));
    assert(copied[0] == data[17] && copied[7] == data[24]);
    assert(!view.readAt(data.size() - 2, copied.data(), copied.size()));
}

void testHfs0RejectsMalformedMetadataAndRanges() {
    auto built = makeHfs0({{"a.nca", std::vector<uint8_t>(8, 0x11), 8}});
    auto corrupt = built.bytes;
    corrupt[0] = 'X';
    MemorySource badMagic(std::move(corrupt));
    Hfs0Archive archive;
    assert(archive.parse(badMagic).error == Hfs0Error::InvalidMagic);

    corrupt = built.bytes;
    put32(corrupt, 0x10 + 0x14, 9); // hashed range larger than the entry.
    MemorySource badHashRange(std::move(corrupt));
    assert(archive.parse(badHashRange).error == Hfs0Error::HashedRangeExceedsEntry);

    corrupt = built.bytes;
    put64(corrupt, 0x10 + 8, UINT64_MAX);
    MemorySource outOfBounds(std::move(corrupt));
    assert(archive.parse(outOfBounds).error == Hfs0Error::FileRangeOutOfBounds);

    corrupt = built.bytes;
    put32(corrupt, 8, 0xFFFFFFFFu);
    MemorySource excessiveStrings(std::move(corrupt));
    assert(archive.parse(excessiveStrings).error == Hfs0Error::StringTableTooLarge);
}

void testHfs0RejectsHashMismatchAndWrongSource() {
    auto built = makeHfs0({{"asset.nca", std::vector<uint8_t>(16, 0x42), 16}});
    MemorySource source(built.bytes);
    Hfs0Archive archive;
    assert(archive.parse(source).ok());
    MemorySource other(built.bytes);
    assert(archive.verifyEntryHash(other, "asset.nca").error ==
           Hfs0Error::WrongArchiveSource);

    const auto* entry = archive.findEntry("asset.nca");
    assert(entry != nullptr);
    source.bytes()[static_cast<size_t>(archive.dataRegionOffset() + entry->offset)] ^= 1;
    assert(archive.verifyEntryHash(source, "asset.nca").error == Hfs0Error::HashMismatch);
}

void testNestedHfs0EntrySource() {
    const auto secure = makeValidSecurePartition();
    const auto root = makeValidRoot(secure);
    MemorySource source(root.bytes);
    Hfs0Archive rootArchive;
    assert(rootArchive.parse(source).ok());
    assert(rootArchive.verifyEntryHash(source, "secure").ok());
    Hfs0EntryByteSource secureSource(rootArchive, source, "secure");
    assert(secureSource.isValid());
    Hfs0Archive secureArchive;
    assert(secureArchive.parse(secureSource).ok());
    assert(secureArchive.entries().size() == 1);
    assert(secureArchive.verifyEntryHash(
        secureSource, "0102030405060708090a0b0c0d0e0f10.nca").ok());
}

void testXciRootAndSecurePartitionVerification() {
    const auto secure = makeValidSecurePartition();
    const auto root = makeValidRoot(secure);
    MemorySource source(makeXci(root));
    XciReader reader;
    const auto result = reader.parse(source);
    assert(result.ok());
    assert(result.rootHeaderHashVerified);
    assert(result.securePartitionHashVerified);
    assert(result.rootPartitionCount == 1);
    assert(result.rootPartitionHashesVerified == 1);
    assert(result.rootPartitionHashBytesVerified == secure.headerSize);
    assert(result.secureEntryCount == 1);
    assert(result.secureNcaCount == 1);
    assert(result.secureEntryHashesVerified == 1);
    assert(result.secureHashBytesVerified == 0x200);
    assert(reader.packageIdHex() == "a0a1a2a3a4a5a6a7");
    assert(reader.rootHfs0Offset() == 0x10000);
    assert(reader.rootHeaderSize() == root.headerSize);
}

void testXciRejectsCardHeaderRootAndSecureTampering() {
    const auto secure = makeValidSecurePartition();
    const auto root = makeValidRoot(secure);
    auto bytes = makeXci(root);
    bytes[0x1000 + 0x100] = 'X';
    MemorySource badMagic(std::move(bytes));
    XciReader reader;
    assert(reader.parse(badMagic).error == XciError::InvalidCardHeaderMagic);

    bytes = makeXci(root);
    bytes[0x1000 + 0x140] ^= 1;
    MemorySource badRootHash(std::move(bytes));
    assert(reader.parse(badRootHash).error == XciError::RootHeaderHashMismatch);

    bytes = makeXci(root);
    put64(bytes, 0x1000 + 0x130, 0x78);
    MemorySource badRootOffset(std::move(bytes));
    assert(reader.parse(badRootOffset).error == XciError::UnsupportedPartitionOffset);

    auto badSecureFiles = std::vector<FileFixture>{
        {"0102030405060708090a0b0c0d0e0f10.nca",
         std::vector<uint8_t>(0x200, 0x77), 0x200}};
    auto badSecure = makeHfs0(badSecureFiles);
    auto badRoot = makeValidRoot(badSecure);
    bytes = makeXci(badRoot);
    // Mutate secure NCA data without changing the nested HFS0 metadata hash.
    bytes[0x10000 + badRoot.headerSize + badSecure.headerSize] ^= 0x01;
    MemorySource badSecureContent(std::move(bytes));
    assert(reader.parse(badSecureContent).error == XciError::SecureEntryHashFailed);
}

void testXciRequiresSecurePartitionAndRejectsChangedSource() {
    const auto noSecure = makeHfs0({{"normal", std::vector<uint8_t>(0x200), 0x10}});
    MemorySource missingSecure(makeXci(noSecure));
    XciReader reader;
    assert(reader.parse(missingSecure).error == XciError::SecurePartitionMissing);

    const auto secure = makeValidSecurePartition();
    const auto root = makeValidRoot(secure);
    MemorySource changing(makeXci(root));
    changing.invalidate();
    assert(reader.parse(changing).error == XciError::SourceChanged);
}

std::vector<uint8_t> makePfs0(
    const std::string& name, const std::vector<uint8_t>& payload) {
    const size_t stringsSize = name.size() + 1;
    const size_t dataOffset = 0x10 + 0x18 + stringsSize;
    std::vector<uint8_t> out(dataOffset + payload.size(), 0);
    out[0] = 'P'; out[1] = 'F'; out[2] = 'S'; out[3] = '0';
    put32(out, 4, 1);
    put32(out, 8, static_cast<uint32_t>(stringsSize));
    put64(out, 0x10, 0);
    put64(out, 0x18, payload.size());
    put32(out, 0x20, 0);
    std::copy(name.begin(), name.end(), out.begin() + 0x28);
    std::copy(payload.begin(), payload.end(), out.begin() + dataOffset);
    return out;
}

void testPackageNcaSourceResolvesPfs0AndXci() {
    const std::vector<uint8_t> payload(0x300, 0x5A);
    MemorySource pfs0Source(makePfs0("0102030405060708090a0b0c0d0e0f10.nca", payload));
    SwitchPackageNcaSource pfs0Nca;
    const auto pfs0Result = pfs0Nca.open(pfs0Source);
    assert(pfs0Result.ok());
    assert(pfs0Nca.format() == "PFS0");
    assert(pfs0Nca.entryName() == "0102030405060708090a0b0c0d0e0f10.nca");
    assert(pfs0Nca.entrySize() == payload.size());
    std::array<uint8_t, 8> sample{};
    assert(pfs0Nca.entrySource()->readAt(7, sample.data(), sample.size()));
    assert(sample.front() == 0x5A && sample.back() == 0x5A);

    const auto secure = makeValidSecurePartition();
    const auto root = makeValidRoot(secure);
    MemorySource xciSource(makeXci(root));
    SwitchPackageNcaSource xciNca;
    const auto xciResult = xciNca.open(xciSource);
    assert(xciResult.ok());
    assert(xciNca.format() == "XCI");
    assert(xciNca.entryName() == "0102030405060708090a0b0c0d0e0f10.nca");
    assert(xciNca.entrySize() == 0x200);
    assert(xciNca.isValid());
    assert(xciNca.entrySource()->readAt(13, sample.data(), sample.size()));
}

std::vector<uint8_t> makeMultiPfs0(const std::vector<FileFixture>& files) {
    std::vector<uint8_t> strings;
    size_t dataSize = 0;
    for (const auto& file : files) {
        strings.insert(strings.end(), file.name.begin(), file.name.end());
        strings.push_back(0);
        dataSize += file.bytes.size();
    }
    const size_t dataOffset = 0x10 + files.size() * 0x18 + strings.size();
    std::vector<uint8_t> out(dataOffset + dataSize, 0);
    out[0] = 'P'; out[1] = 'F'; out[2] = 'S'; out[3] = '0';
    put32(out, 4, static_cast<uint32_t>(files.size()));
    put32(out, 8, static_cast<uint32_t>(strings.size()));
    size_t nameOffset = 0;
    size_t dataCursor = 0;
    for (size_t i = 0; i < files.size(); ++i) {
        const auto& file = files[i];
        const size_t record = 0x10 + i * 0x18;
        put64(out, record, dataCursor);
        put64(out, record + 8, file.bytes.size());
        put32(out, record + 16, static_cast<uint32_t>(nameOffset));
        if (!file.bytes.empty())
            std::copy(file.bytes.begin(), file.bytes.end(), out.begin() + dataOffset + dataCursor);
        dataCursor += file.bytes.size();
        nameOffset += file.name.size() + 1u;
    }
    std::copy(strings.begin(), strings.end(), out.begin() + 0x10 + files.size() * 0x18);
    return out;
}

void testPackageNcaSourceEnumeratesAndSelectsAllPfs0AndXciNcas() {
    const std::vector<uint8_t> program(0x300, 0x31);
    const std::vector<uint8_t> meta(0x500, 0x72);
    MemorySource pfs0Source(makeMultiPfs0({
        {"0102030405060708090a0b0c0d0e0f10.nca", program, 0},
        {"1112131415161718191a1b1c1d1e1f20.cnmt.nca", meta, 0},
        {"readme.txt", std::vector<uint8_t>(7, 0x55), 0}
    }));
    SwitchPackageNcaSource pfs0;
    assert(pfs0.open(pfs0Source).ok());
    std::vector<SwitchPackageNcaEntryInfo> entries;
    assert(pfs0.enumerateNcaEntries(entries).ok());
    assert(entries.size() == 2);
    assert(entries[0].name == "0102030405060708090a0b0c0d0e0f10.nca");
    assert(!entries[0].isContentMetaNca);
    assert(entries[1].name == "1112131415161718191a1b1c1d1e1f20.cnmt.nca");
    assert(entries[1].isContentMetaNca && entries[1].size == meta.size());

    assert(pfs0.openEntry(entries[1].name).ok());
    assert(pfs0.entryName() == entries[1].name);
    assert(pfs0.entrySize() == meta.size());
    std::array<uint8_t, 8> sample{};
    assert(pfs0.entrySource()->readAt(11, sample.data(), sample.size()));
    assert(sample.front() == 0x72 && sample.back() == 0x72);
    assert(pfs0.openEntry("missing.cnmt.nca").error ==
           SwitchPackageNcaSourceError::NoNonEmptyNcaEntry);

    const auto secure = makeHfs0({
        {"0102030405060708090a0b0c0d0e0f10.nca", program, 0x200},
        {"1112131415161718191a1b1c1d1e1f20.cnmt.nca", meta, 0x200}
    });
    const auto root = makeValidRoot(secure);
    MemorySource xciSource(makeXci(root));
    SwitchPackageNcaSource xci;
    assert(xci.open(xciSource).ok());
    assert(xci.enumerateNcaEntries(entries).ok());
    assert(entries.size() == 2);
    assert(!entries[0].isContentMetaNca);
    assert(entries[1].isContentMetaNca);
    assert(xci.openEntry(entries[1].name).ok());
    assert(xci.entryName() == entries[1].name);
    assert(xci.entrySize() == meta.size());
    assert(xci.entrySource()->readAt(17, sample.data(), sample.size()));
    assert(sample.front() == 0x72 && sample.back() == 0x72);
}

void testPackageNcaSourceRejectsUnsupportedAndMissingNca() {
    MemorySource unsupported(std::vector<uint8_t>{'N', 'O', 'P', 'E'});
    SwitchPackageNcaSource unsupportedNca;
    assert(unsupportedNca.open(unsupported).error ==
           SwitchPackageNcaSourceError::UnsupportedPackageFormat);

    const auto noNcaPartition = makeHfs0({
        {"metadata.cnmt", std::vector<uint8_t>(0x40, 0x31), 0x40}});
    MemorySource noNcaXci(makeXci(makeValidRoot(noNcaPartition)));
    SwitchPackageNcaSource missingNca;
    assert(missingNca.open(noNcaXci).error ==
           SwitchPackageNcaSourceError::NoNonEmptyNcaEntry);
}

} // namespace

int main() {
    testHfs0ParseAndVerifyHash();
    testHfs0RejectsMalformedMetadataAndRanges();
    testHfs0RejectsHashMismatchAndWrongSource();
    testNestedHfs0EntrySource();
    testXciRootAndSecurePartitionVerification();
    testXciRejectsCardHeaderRootAndSecureTampering();
    testXciRequiresSecurePartitionAndRejectsChangedSource();
    testPackageNcaSourceResolvesPfs0AndXci();
    testPackageNcaSourceEnumeratesAndSelectsAllPfs0AndXciNcas();
    testPackageNcaSourceRejectsUnsupportedAndMissingNca();
    return 0;
}
