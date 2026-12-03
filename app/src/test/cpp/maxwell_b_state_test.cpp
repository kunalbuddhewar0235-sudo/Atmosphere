#include "maxwell_b_state.h"
#include <cassert>
#include <cstdint>
#include <iostream>
#include <vector>
#include <utility>
using namespace peanuts::maxwell;
static void write(std::vector<uint32_t>& words,uint8_t sub,uint16_t method,uint32_t value){
 words.push_back((3u<<29u)|(static_cast<uint32_t>(sub)<<13u)|(method>>2u)); words.push_back(value);
}
static DecodeResult decode(const std::vector<uint32_t>& words){return decodePushbuffer(words.data(),words.size());}
int main(){
 {std::vector<uint32_t>w;write(w,0,0,0xB197);write(w,0,0x1c20,0x1000|16);write(w,0,0x1c24,0x12);write(w,0,0x1c28,0x3456789);write(w,0,0x1c2c,1);write(w,0,0x1168,(2u)|(12u<<7u)|(1u<<21u)|(7u<<27u));auto r=decode(w);assert(r.ok);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.classBindings==1&&q.recognized==6&&q.unhandled==0);assert(s.objectClass(0)==kMaxwellBClassId);const auto&v=s.vertexStream(0,false,2);assert(v.formatValid&&v.enabled&&v.stride==16&&v.addressValid&&v.address==0x1203456789ull&&v.frequencyValid&&v.frequency==1);const auto&a=s.vertexAttribute(0,false,2);assert(a.valid&&a.active&&a.stream==2&&a.offset==12&&a.componentFormat==1&&a.numericType==7);}
 {std::vector<uint32_t>w;write(w,0,0,0xB197);write(w,0,0x17c8,0);write(w,0,0x17cc,0x1000);write(w,0,0x17d0,0);write(w,0,0x17d4,0x100f);write(w,0,0x17d8,1);write(w,0,0x17e8,(4u<<28u)|(3u<<16u)|1u);auto r=decode(w);assert(r.ok);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.draws==1);const auto&ib=s.indexBuffer(0);assert(ib.addressValid&&ib.limitValid&&ib.sizeValid&&ib.elementSize==IndexElementSize::UInt16);assert(s.drawCount()==1);const auto&d=s.drawCommands()[0];assert(d.indexed&&d.first==1&&d.count==3&&d.topology==4&&d.indexElementBytes==2);}
 {std::vector<uint32_t>w;write(w,0,0,0xB197);write(w,0,0x1214,(4u<<28u)|(5u<<16u)|2u);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.draws==1&&!s.drawCommands()[0].indexed&&s.drawCommands()[0].first==2&&s.drawCommands()[0].count==5);}
 {std::vector<uint32_t>w;write(w,0,0,0xB197);write(w,0,0x17c8,0);write(w,0,0x17cc,0x1000);write(w,0,0x17d0,0);write(w,0,0x17d4,0x1003);write(w,0,0x17d8,3);write(w,0,0x17ec,(4u<<28u)|(5u<<16u));auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(!q.ok&&q.error=="invalidIndexElementSize"&&s.drawCount()==0&&s.writeCount()==0);}
 {std::vector<uint32_t>w;write(w,0,0,0xB197);write(w,0,0x17e8,(4u<<28u)|(1u<<16u));auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(!q.ok&&q.error=="incompleteIndexBufferState"&&s.writeCount()==0);}
 {std::vector<uint32_t>w;write(w,0,0,0xB197);write(w,0,0x1c24,0x12);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(q.ok);assert(!s.vertexStream(0,false,2).addressValid);}
 {std::vector<uint32_t>w;write(w,0,0,0x1234);write(w,0,0x1214,(4u<<28u)|(1u<<16u));auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.unhandled==1&&q.draws==0);}
 {std::vector<uint32_t>w;write(w,0,0,0xB197);write(w,0,0x1214,(15u<<28u)|(1u<<16u));auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(!q.ok&&q.error=="invalidArrayDraw"&&s.drawCount()==0);}
 // Conservative index-limit boundary: below is accepted; equal/above is rejected.
 for (const auto& test : std::vector<std::pair<uint32_t,bool>>{{0x1007u,false},{0x1008u,false},{0x1009u,true}}) {
  std::vector<uint32_t> w;
  write(w,0,0,0xB197);
  write(w,0,0x17c8,0); write(w,0,0x17cc,0x1000);
  write(w,0,0x17d0,0); write(w,0,0x17d4,test.first);
  write(w,0,0x17d8,1);
  write(w,0,0x17e8,(4u<<28u)|(3u<<16u)|1u);
  auto r=decode(w); assert(r.ok);
  MaxwellBState s; auto q=s.apply(r);
  assert(q.ok==test.second);
  if (test.second) assert(s.drawCount()==1 && s.writeCount()==7);
  else assert(q.error=="indexedDrawExceedsConservativeLimit" && s.drawCount()==0 && s.writeCount()==0);
 }
 {std::vector<uint32_t>w;write(w,0,0,0xB197);write(w,0,0x1880,1);write(w,0,0x1c0c,4);write(w,0,0x18c4,1);write(w,0,0x1d1c,8);auto r=decode(w);assert(r.ok);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.recognized==5);const auto&a=s.vertexStream(0,false,0);assert(a.instanced&&a.instanceRateValid&&a.frequencyValid&&a.frequency==4);const auto&b=s.vertexStream(0,true,1);assert(b.instanced&&b.instanceRateValid&&b.frequencyValid&&b.frequency==8);}
 // All three indexed SUBSEQUENT method encodings are decoded with their own
 // documented element width and retained as subsequent-instance draw events.
 for (const auto& item : std::vector<std::pair<uint16_t,uint8_t>>{{0x17f0u,4u},{0x17f4u,2u},{0x17f8u,1u}}) {
  std::vector<uint32_t> w;
  write(w,0,0,0xB197);
  write(w,0,0x17c8,0); write(w,0,0x17cc,0x1000);
  write(w,0,0x17d0,0); write(w,0,0x17d4,0x101f);
  write(w,0,0x17d8,item.second==4u?2u:(item.second==2u?1u:0u));
  write(w,0,item.first,(4u<<28u)|(3u<<16u)|1u);
  auto r=decode(w); assert(r.ok);
  MaxwellBState s; auto q=s.apply(r);
  assert(q.ok && q.draws==1 && q.unhandled==0);
  const auto& d=s.drawCommands()[0];
  assert(d.indexed && d.instanceSubsequent && d.indexElementBytes==item.second);
  assert(d.first==1 && d.count==3 && d.topology==4);
 }
 std::cout<<"Maxwell B typed state tests: PASS (15 cases)\\n";
}
