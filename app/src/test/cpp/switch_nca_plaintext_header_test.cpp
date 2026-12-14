#include "switch_nca_plaintext_header.h"
#include <array>
#include <cassert>
#include <cstdint>
using peanuts::content::NcaPlaintextHeaderError;
using peanuts::content::NcaPlaintextHeaderParser;
using peanuts::content::NcaPlaintextHeaderView;
namespace {
void put32(std::array<uint8_t, 0x400>& b, size_t o, uint32_t v) {
    for (unsigned i=0;i<4;++i) b[o+i]=static_cast<uint8_t>(v>>(i*8u));
}
void put64(std::array<uint8_t, 0x400>& b, size_t o, uint64_t v) {
    put32(b,o,static_cast<uint32_t>(v)); put32(b,o+4,static_cast<uint32_t>(v>>32u));
}
std::array<uint8_t,0x400> validHeader() {
    std::array<uint8_t,0x400> b{};
    b[0x200]='N';b[0x201]='C';b[0x202]='A';b[0x203]='3';
    b[0x204]=1;b[0x205]=0;b[0x206]=7;b[0x220]=9;b[0x207]=2;
    put64(b,0x208,0x2000);put64(b,0x210,0x0100000000010000ull);
    put32(b,0x218,3);put32(b,0x21C,0x12345678);b[0x221]=4;
    for(size_t i=0;i<16;++i)b[0x230+i]=static_cast<uint8_t>(i+1);
    put32(b,0x240,1);put32(b,0x244,4);put32(b,0x248,1);
    return b;
}
void testDecodedFieldsAndSuccessOnlyPublication() {
    auto b=validHeader();NcaPlaintextHeaderView v{};
    assert(NcaPlaintextHeaderParser::parse(b.data(),b.size(),0x3000,v)==NcaPlaintextHeaderError::None);
    assert(v.magicVersion==3&&v.distributionType==1&&v.contentType==0);
    assert(v.keyGeneration==9&&v.keyIndex==2&&v.contentSize==0x2000);
    assert(v.programId==0x0100000000010000ull&&v.contentIndex==3);
    assert(v.sdkAddonVersion==0x12345678&&v.header1SignatureKeyGeneration==4);
    assert(v.rightsId[0]==1&&v.rightsId[15]==16);
    assert(v.sections[0].startSector==1&&v.sections[0].endSector==4&&v.sections[0].hashSectors==1);
    assert(v.sections[1].startSector==0&&v.sections[1].endSector==0);
}
void testRejectsMalformedInputsTransactionally() {
    auto b=validHeader();NcaPlaintextHeaderView v{};v.programId=0xDEADBEEF;
    assert(NcaPlaintextHeaderParser::parse(nullptr,b.size(),0x3000,v)==NcaPlaintextHeaderError::InvalidSource);
    assert(v.programId==0xDEADBEEF);
    assert(NcaPlaintextHeaderParser::parse(b.data(),b.size()-1,0x3000,v)==NcaPlaintextHeaderError::HeaderTooSmall);
    assert(NcaPlaintextHeaderParser::parse(b.data(),b.size(),0xBFF,v)==NcaPlaintextHeaderError::NcaEntryTooSmall);
    b[0x203]='4';assert(NcaPlaintextHeaderParser::parse(b.data(),b.size(),0x3000,v)==NcaPlaintextHeaderError::InvalidMagic);
    b=validHeader();b[0x204]=2;assert(NcaPlaintextHeaderParser::parse(b.data(),b.size(),0x3000,v)==NcaPlaintextHeaderError::InvalidDistributionType);
    b=validHeader();b[0x205]=6;assert(NcaPlaintextHeaderParser::parse(b.data(),b.size(),0x3000,v)==NcaPlaintextHeaderError::InvalidContentType);
    b=validHeader();put64(b,0x208,0x4000);
    assert(NcaPlaintextHeaderParser::parse(b.data(),b.size(),0x3000,v)==NcaPlaintextHeaderError::ContentSizeOutOfBounds);
    b=validHeader();put32(b,0x240,5);put32(b,0x244,4);
    assert(NcaPlaintextHeaderParser::parse(b.data(),b.size(),0x3000,v)==NcaPlaintextHeaderError::InvalidSectionRange);
    assert(v.programId==0xDEADBEEF);
}
}
int main(){testDecodedFieldsAndSuccessOnlyPublication();testRejectsMalformedInputsTransactionally();return 0;}
