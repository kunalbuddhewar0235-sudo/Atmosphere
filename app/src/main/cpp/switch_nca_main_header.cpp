#include "switch_nca_main_header.h"
#include <algorithm>
namespace peanuts::content {
namespace {
uint32_t readU32(const uint8_t* p) { return uint32_t(p[0])|(uint32_t(p[1])<<8u)|(uint32_t(p[2])<<16u)|(uint32_t(p[3])<<24u); }
uint64_t readU64(const uint8_t* p) { return uint64_t(readU32(p))|(uint64_t(readU32(p+4))<<32u); }
int ncaFormatVersion(const uint8_t* magic) {
 static constexpr uint8_t magics[4][4]={{'N','C','A','0'},{'N','C','A','1'},{'N','C','A','2'},{'N','C','A','3'}};
 for(int v=0;v<4;++v){bool match=true;for(size_t i=0;i<4;++i)match=match&&magic[i]==magics[v][i];if(match)return v;} return -1;
}
}
NcaMainHeaderParseResult NcaMainHeaderParser::parseDecryptedHeader(
 const uint8_t* header,size_t headerSize,uint64_t ncaEntrySize,NcaMainHeaderMetadata& output) {
 if(!header)return {NcaMainHeaderError::InvalidBuffer};
 if(headerSize<kMainHeaderSize)return {NcaMainHeaderError::BufferTooSmall};
 if(ncaEntrySize<kMainHeaderSize)return {NcaMainHeaderError::EntryTooSmall};
 const int version=ncaFormatVersion(header+kMagicOffset);
 if(version<0)return {NcaMainHeaderError::InvalidMagic};
 const uint8_t distribution=header[0x204];
 if(distribution>1u)return {NcaMainHeaderError::InvalidDistributionType};
 const uint8_t contentType=header[0x205];
 if(contentType>5u)return {NcaMainHeaderError::InvalidContentType};
 const uint64_t contentSize=readU64(header+0x208);
 if(contentSize<kMainHeaderSize)return {NcaMainHeaderError::InvalidContentSize};
 if(contentSize>ncaEntrySize)return {NcaMainHeaderError::ContentSizeExceedsEntry};
 NcaMainHeaderMetadata candidate{};
 candidate.formatVersion=static_cast<uint8_t>(version);
 candidate.distributionType=distribution;
 candidate.contentType=contentType;
 candidate.keyGeneration=header[0x206];
 candidate.keyIndex=header[0x207];
 candidate.contentSize=contentSize;
 candidate.programId=readU64(header+0x210);
 candidate.contentIndex=readU32(header+0x218);
 candidate.sdkAddonVersion=readU32(header+0x21C);
 candidate.keyGeneration2=header[0x220];
 candidate.properKeyGeneration=std::max(candidate.keyGeneration,candidate.keyGeneration2);
 for(size_t i=0;i<candidate.rightsId.size();++i)candidate.rightsId[i]=header[kRightsIdOffset+i];
 for(size_t i=0;i<candidate.fileSystems.size();++i){
  const uint8_t* raw=header+kFileSystemInfoOffset+i*0x10u;
  candidate.fileSystems[i]={readU32(raw),readU32(raw+4),readU32(raw+8),readU32(raw+12)};
 }
 output=candidate;
 return {NcaMainHeaderError::None};
}
}
