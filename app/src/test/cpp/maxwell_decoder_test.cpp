#include "maxwell_decoder.h"
#include "maxwell_register_state.h"
#include <cassert>
#include <cstdint>
#include <iostream>
#include <vector>
using peanuts::maxwell::decodePushbuffer;
static uint32_t h(uint32_t type,uint32_t count,uint32_t sub,uint32_t addr){return (type<<29)|(count<<16)|(sub<<13)|(addr>>2);}
int main(){
 {std::vector<uint32_t> v={h(1,2,0,0x100),0x11,0x22};auto r=decodePushbuffer(v.data(),v.size());assert(r.ok&&r.packets==1&&r.writes.size()==2);assert(r.writes[0].method==0x100&&r.writes[1].method==0x104&&r.writes[1].value==0x22);}
 {std::vector<uint32_t> v={h(5,2,2,0x300),0xaa,0xbb};auto r=decodePushbuffer(v.data(),v.size());assert(r.ok&&r.writes.size()==2&&r.writes[0].method==0x300&&r.writes[1].method==0x300);}
 {std::vector<uint32_t> v={h(3,0,1,0x200),0xcc};auto r=decodePushbuffer(v.data(),v.size());assert(r.ok&&r.writes.size()==1&&r.writes[0].method==0x200);}
 {std::vector<uint32_t> v={h(4,0x123,3,0x400)};auto r=decodePushbuffer(v.data(),v.size());assert(r.ok&&r.writes.size()==1&&r.writes[0].value==0x123&&r.writes[0].method==0x400);}
 {std::vector<uint32_t> v={h(1,2,0,0x100),0x11};auto r=decodePushbuffer(v.data(),v.size());assert(!r.ok&&r.error=="truncatedPayload");}
 {std::vector<uint32_t> v={h(6,1,0,0),0x11};auto r=decodePushbuffer(v.data(),v.size());assert(!r.ok&&r.error=="unsupportedHeaderOpcode");}
 {std::vector<uint32_t> v={h(1,0,0,0x100)};auto r=decodePushbuffer(v.data(),v.size());assert(!r.ok&&r.error=="zeroPayloadCount");}
 {std::vector<uint32_t> v={h(1,2,0,0x7ffc),0x11,0x22};auto r=decodePushbuffer(v.data(),v.size());assert(!r.ok&&r.error=="methodAddressOverflow");}
 {std::vector<uint32_t> v={h(1,2,0,0x100),0x11,0x22};auto r=decodePushbuffer(v.data(),v.size(),1);assert(!r.ok&&r.error=="writeLimitExceeded");}
 std::cout<<"Maxwell pushbuffer decoder tests: PASS (9 cases)\n";
}
