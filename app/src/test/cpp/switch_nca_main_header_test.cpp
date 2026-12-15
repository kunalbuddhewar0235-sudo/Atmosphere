#include "switch_nca_main_header.h"
#include <array>
#include <cassert>
#include <cstdint>
using namespace peanuts::content;
namespace {
void u32(uint8_t* p,uint32_t v){p[0]=uint8_t(v);p[1]=uint8_t(v>>8);p[2]=uint8_t(v>>16);p[3]=uint8_t(v>>24);}
void u64(uint8_t* p,uint64_t v){u32(p,uint32_t(v));u32(p+4,uint32_t(v>>32));}
std::array<uint8_t,0x400> valid(){
 std::array<uint8_t,0x400> b{}; b[0x200]='N';b[0x201]='C';b[0x202]='A';b[0x203]='3';
 b[0x204]=1;b[0x205]=2;b[0x206]=4;b[0x207]=1;u64(b.data()+0x208,0x4000);
 u64(b.data()+0x210,0x0102030405060708ull);u32(b.data()+0x218,0x11223344);u32(b.data()+0x21c,0x55667788);b[0x220]=7;
 for(size_t i=0;i<16;++i)b[0x230+i]=uint8_t(i+1);
 u32(b.data()+0x240,2);u32(b.data()+0x244,16);u32(b.data()+0x248,1);return b;
}
void validFields(){
 auto b=valid();NcaMainHeaderMetadata m{};auto r=NcaMainHeaderParser::parseDecryptedHeader(b.data(),b.size(),0x4000,m);
 assert(r.ok()&&m.formatVersion==3&&m.distributionType==1&&m.contentType==2);
 assert(m.keyGeneration==4&&m.keyGeneration2==7&&m.properKeyGeneration==7&&m.keyIndex==1);
 assert(m.contentSize==0x4000&&m.programId==0x0102030405060708ull);
 assert(m.contentIndex==0x11223344&&m.sdkAddonVersion==0x55667788);
 assert(m.rightsId.front()==1&&m.rightsId.back()==16);
 assert(m.fileSystems[0].startSector==2&&m.fileSystems[0].endSector==16&&m.fileSystems[0].hashSectors==1);
}
void versionsAndInvalidInputs(){
 auto b=valid();for(uint8_t v=0;v<4;++v){b[0x203]=uint8_t('0'+v);NcaMainHeaderMetadata m{};auto r=NcaMainHeaderParser::parseDecryptedHeader(b.data(),b.size(),0x4000,m);assert(r.ok()&&m.formatVersion==v);}
 NcaMainHeaderMetadata m{};m.contentSize=0xbeef;
 auto r=NcaMainHeaderParser::parseDecryptedHeader(nullptr,b.size(),0x4000,m);assert(r.error==NcaMainHeaderError::InvalidBuffer&&m.contentSize==0xbeef);
 r=NcaMainHeaderParser::parseDecryptedHeader(b.data(),b.size()-1,0x4000,m);assert(r.error==NcaMainHeaderError::BufferTooSmall);
 r=NcaMainHeaderParser::parseDecryptedHeader(b.data(),b.size(),0x3ff,m);assert(r.error==NcaMainHeaderError::EntryTooSmall);
 b[0x200]='X';r=NcaMainHeaderParser::parseDecryptedHeader(b.data(),b.size(),0x4000,m);assert(r.error==NcaMainHeaderError::InvalidMagic);
}
void invalidFields(){
 auto b=valid();NcaMainHeaderMetadata m{};
 b[0x204]=2;auto r=NcaMainHeaderParser::parseDecryptedHeader(b.data(),b.size(),0x4000,m);assert(r.error==NcaMainHeaderError::InvalidDistributionType);
 b=valid();b[0x205]=6;r=NcaMainHeaderParser::parseDecryptedHeader(b.data(),b.size(),0x4000,m);assert(r.error==NcaMainHeaderError::InvalidContentType);
 b=valid();u64(b.data()+0x208,0x3ff);r=NcaMainHeaderParser::parseDecryptedHeader(b.data(),b.size(),0x4000,m);assert(r.error==NcaMainHeaderError::InvalidContentSize);
 b=valid();u64(b.data()+0x208,0x4001);r=NcaMainHeaderParser::parseDecryptedHeader(b.data(),b.size(),0x4000,m);assert(r.error==NcaMainHeaderError::ContentSizeExceedsEntry);
}
}
int main(){validFields();versionsAndInvalidInputs();invalidFields();}
