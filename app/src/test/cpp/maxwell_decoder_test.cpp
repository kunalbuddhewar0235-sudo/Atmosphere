#include "maxwell_decoder.h"
#include "maxwell_register_state.h"
#include "maxwell_method_dispatch.h"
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

 {peanuts::maxwell::RegisterState s;std::vector<uint32_t> v={h(1,2,0,0x100),0x11,0x22};auto r=decodePushbuffer(v.data(),v.size());assert(s.apply(r));uint32_t x=0;assert(s.read(0,0x100,x)&&x==0x11);assert(s.read(0,0x104,x)&&x==0x22);assert(s.registerCount()==2&&s.writeCount()==2);}
 {peanuts::maxwell::RegisterState s;std::vector<uint32_t> v={h(1,2,0,0x100),0x11,0x22,h(1,1,0,0x100),0x33};auto r=decodePushbuffer(v.data(),v.size());assert(s.apply(r));uint32_t x=0;assert(s.read(0,0x100,x)&&x==0x33);assert(s.registerCount()==2&&s.writeCount()==3);}
 {peanuts::maxwell::RegisterState s;std::vector<uint32_t> v={h(1,2,0,0x100),0x11,0x22};auto r=decodePushbuffer(v.data(),v.size());assert(!s.apply(r,1));assert(s.registerCount()==0&&s.writeCount()==0);}
 {peanuts::maxwell::RegisterState s;peanuts::maxwell::DecodeResult bad;assert(!s.apply(bad));assert(s.registerCount()==0);}
 {peanuts::maxwell::MethodDispatcher d;assert(d.bind(0,0x100,"test.scalar"));assert(d.bind(1,0x200,"test.queue"));assert(!d.bind(0,0x100,"duplicate"));std::vector<uint32_t> v={h(1,2,0,0x100),0x11,0x22,h(3,0,1,0x200),0x33};auto r=decodePushbuffer(v.data(),v.size());peanuts::maxwell::RegisterState s;auto q=d.dispatch(r,s);assert(q.ok&&q.writes==3&&q.matched==2&&q.unhandled==1&&s.registerCount()==3);}
 {peanuts::maxwell::MethodDispatcher d;assert(!d.bind(8,0x100,"bad"));assert(!d.bind(0,0x101,"unaligned"));assert(!d.bind(0,0x100,""));}
 {peanuts::maxwell::MethodDispatcher d;peanuts::maxwell::RegisterState s;std::vector<uint32_t> v={h(1,2,0,0x100),0x11,0x22};auto r=decodePushbuffer(v.data(),v.size());auto q=d.dispatch(r,s,1);assert(!q.ok&&q.error=="dispatchEventLimitExceeded"&&s.registerCount()==0);}
 {peanuts::maxwell::MethodDispatcher d;peanuts::maxwell::RegisterState s;peanuts::maxwell::DecodeResult bad;auto q=d.dispatch(bad,s);assert(!q.ok&&q.error=="decodeResultNotSuccessful"&&s.registerCount()==0);}

 // A valid prefix followed by a malformed packet must not leak partial writes.
 {std::vector<uint32_t> v={h(1,1,0,0x100),0x11,h(6,1,0,0),0x22};auto r=decodePushbuffer(v.data(),v.size());assert(!r.ok&&r.error=="unsupportedHeaderOpcode");assert(r.writes.empty()&&r.packets==2);}
 // Truncation after a valid packet is equally transactional.
 {std::vector<uint32_t> v={h(1,1,0,0x100),0x11,h(1,2,0,0x200),0x22};auto r=decodePushbuffer(v.data(),v.size());assert(!r.ok&&r.error=="truncatedPayload");assert(r.writes.empty()&&r.packets==2);}
 // Hitting the caller write cap after an already decoded packet clears the prefix.
 {std::vector<uint32_t> v={h(4,0x11,0,0x100),h(4,0x22,0,0x104)};auto r=decodePushbuffer(v.data(),v.size(),1);assert(!r.ok&&r.error=="writeLimitExceeded");assert(r.writes.empty()&&r.packets==2);}
 std::cout<<"Maxwell decoder/register/dispatch tests: PASS (20 cases)\\n";
}
