#pragma once
#include <array>
#include <cstddef>
#include <cstdint>
namespace peanuts::content {
enum class NcaMainHeaderError : uint8_t { None, InvalidBuffer, BufferTooSmall, EntryTooSmall, InvalidMagic, InvalidDistributionType, InvalidContentType, InvalidContentSize, ContentSizeExceedsEntry };
struct NcaFileSystemInfo { uint32_t startSector=0, endSector=0, hashSectors=0, reserved=0; };
struct NcaMainHeaderMetadata {
 uint8_t formatVersion=0, distributionType=0, contentType=0, keyGeneration=0, keyGeneration2=0, properKeyGeneration=0, keyIndex=0;
 uint64_t contentSize=0, programId=0;
 uint32_t contentIndex=0, sdkAddonVersion=0;
 std::array<uint8_t,16> rightsId{};
 std::array<NcaFileSystemInfo,4> fileSystems{};
};
struct NcaMainHeaderParseResult { NcaMainHeaderError error=NcaMainHeaderError::None; bool ok() const { return error==NcaMainHeaderError::None; } };
// Parses a 0x400-byte main header that has already been decrypted by a separately verified implementation.
class NcaMainHeaderParser {
public:
 static constexpr size_t kMainHeaderSize=0x400, kMagicOffset=0x200, kRightsIdOffset=0x230, kFileSystemInfoOffset=0x240;
 static NcaMainHeaderParseResult parseDecryptedHeader(const uint8_t* decryptedHeader,size_t headerSize,uint64_t ncaEntrySize,NcaMainHeaderMetadata& output);
};
}
