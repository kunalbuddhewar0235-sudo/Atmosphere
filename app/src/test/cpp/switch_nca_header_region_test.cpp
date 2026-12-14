#include "switch_nca_header_region.h"

#include <algorithm>
#include <array>
#include <cassert>
#include <cstdint>
#include <vector>

using peanuts::content::NcaHeaderRegionError;
using peanuts::content::NcaHeaderRegionReader;
using peanuts::content::ReadOnlyByteSource;

namespace {
class MemorySource final : public ReadOnlyByteSource {
public:
    explicit MemorySource(size_t size) : bytes_(size) {
        for (size_t i = 0; i < bytes_.size(); ++i)
            bytes_[i] = static_cast<uint8_t>((i * 37u) & 0xFFu);
    }
    uint64_t size() const override { return bytes_.size(); }
    bool readAt(uint64_t offset, uint8_t* destination, size_t count) const override {
        if (fail_ || (count != 0 && destination == nullptr) ||
            offset > bytes_.size() || count > bytes_.size() - static_cast<size_t>(offset))
            return false;
        std::copy_n(bytes_.data() + static_cast<size_t>(offset), count, destination);
        return true;
    }
    void fail(bool value) { fail_ = value; }
private:
    std::vector<uint8_t> bytes_;
    bool fail_ = false;
};

class ChangingSource final : public ReadOnlyByteSource {
public:
    ChangingSource() : bytes_(NcaHeaderRegionReader::kEncryptedRegionSize, 0xA7) {}
    uint64_t size() const override { return bytes_.size() + (changed_ ? 1u : 0u); }
    bool readAt(uint64_t offset, uint8_t* destination, size_t count) const override {
        if (offset != 0 || count > bytes_.size()) return false;
        std::copy_n(bytes_.data(), count, destination);
        changed_ = true;
        return true;
    }
private:
    std::vector<uint8_t> bytes_;
    mutable bool changed_ = false;
};

void testReadsCompleteEncryptedHeaderRegionTransactionally() {
    MemorySource source(NcaHeaderRegionReader::kEncryptedRegionSize + 17u);
    std::array<uint8_t, NcaHeaderRegionReader::kEncryptedRegionSize> output{};
    output.fill(0xCC);
    const auto result = NcaHeaderRegionReader::readEncryptedRegion(
        source, output.data(), output.size());
    assert(result.ok());
    assert(result.bytesRead == 0xC00);
    assert(output[0] == 0);
    assert(output[1] == 37u);
    assert(output[output.size() - 1] ==
           static_cast<uint8_t>(((output.size() - 1u) * 37u) & 0xFFu));
}

void testInvalidDestinationAndCapacity() {
    MemorySource source(NcaHeaderRegionReader::kEncryptedRegionSize);
    std::array<uint8_t, NcaHeaderRegionReader::kEncryptedRegionSize> output{};
    output.fill(0x5B);
    auto result = NcaHeaderRegionReader::readEncryptedRegion(
        source, nullptr, output.size());
    assert(result.error == NcaHeaderRegionError::InvalidDestination);
    result = NcaHeaderRegionReader::readEncryptedRegion(
        source, output.data(), output.size() - 1u);
    assert(result.error == NcaHeaderRegionError::BufferTooSmall);
    assert(std::all_of(output.begin(), output.end(),
                       [](uint8_t value) { return value == 0x5B; }));
}

void testShortEntryAndReadFailureDoNotPublishPartialBytes() {
    std::array<uint8_t, NcaHeaderRegionReader::kEncryptedRegionSize> output{};
    output.fill(0x6C);
    MemorySource shortSource(NcaHeaderRegionReader::kEncryptedRegionSize - 1u);
    auto result = NcaHeaderRegionReader::readEncryptedRegion(
        shortSource, output.data(), output.size());
    assert(result.error == NcaHeaderRegionError::EntryTooSmall);
    assert(std::all_of(output.begin(), output.end(),
                       [](uint8_t value) { return value == 0x6C; }));

    MemorySource failedSource(NcaHeaderRegionReader::kEncryptedRegionSize);
    failedSource.fail(true);
    result = NcaHeaderRegionReader::readEncryptedRegion(
        failedSource, output.data(), output.size());
    assert(result.error == NcaHeaderRegionError::ReadFailed);
    assert(std::all_of(output.begin(), output.end(),
                       [](uint8_t value) { return value == 0x6C; }));
}

void testSourceMutationDuringReadIsRejected() {
    ChangingSource source;
    std::array<uint8_t, NcaHeaderRegionReader::kEncryptedRegionSize> output{};
    output.fill(0xD2);
    const auto result = NcaHeaderRegionReader::readEncryptedRegion(
        source, output.data(), output.size());
    assert(result.error == NcaHeaderRegionError::SourceChanged);
    assert(result.bytesRead == 0);
    assert(std::all_of(output.begin(), output.end(),
                       [](uint8_t value) { return value == 0xD2; }));
}
}

int main() {
    testReadsCompleteEncryptedHeaderRegionTransactionally();
    testInvalidDestinationAndCapacity();
    testShortEntryAndReadFailureDoNotPublishPartialBytes();
    testSourceMutationDuringReadIsRejected();
    return 0;
}
