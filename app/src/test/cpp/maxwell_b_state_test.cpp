#include "maxwell_b_state.h"
#include <cassert>
#include <cstdint>
#include <iostream>
#include <vector>
#include <utility>
using namespace peanuts::maxwell;
static void write(std::vector<uint32_t>& words,uint8_t sub,uint16_t method,uint32_t value){
 words.push_back((5u<<29u)|(1u<<16u)|(static_cast<uint32_t>(sub)<<13u)|(method>>2u)); words.push_back(value);
}
static DecodeResult decode(const std::vector<uint32_t>& words){return decodePushbuffer(words.data(),words.size());}
static void bind(std::vector<uint32_t>& w){write(w,0,0,0xB197);}
static void indexState(std::vector<uint32_t>& w,uint32_t limit=0x1020,uint32_t format=1){
 write(w,0,0x17c8,0); write(w,0,0x17cc,0x1000);
 write(w,0,0x17d0,0); write(w,0,0x17d4,limit);
 write(w,0,0x17d8,format);
}
int main(){
 // Existing vertex-array and attribute state regression.
 {std::vector<uint32_t>w;bind(w);write(w,0,0x1c20,0x1000|16);write(w,0,0x1c24,0x12);write(w,0,0x1c28,0x3456789);write(w,0,0x1c2c,1);write(w,0,0x1168,(2u)|(12u<<7u)|(1u<<21u)|(7u<<27u));auto r=decode(w);assert(r.ok);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.classBindings==1&&q.recognized==6&&q.unhandled==0);assert(s.objectClass(0)==kMaxwellBClassId);const auto&v=s.vertexStream(0,2);assert(v.formatValid&&v.enabled&&v.stride==16&&v.addressValid&&v.address==0x1203456789ull&&v.divisorValid&&v.divisor==1);const auto&a=s.vertexAttribute(0,2);assert(a.valid&&a.active&&a.bufferId==2&&a.offset==12&&a.componentFormat==1&&a.numericType==7);}
 // Real non-indexed method sequence: First, BeginGl(primitive), Count, EndGl.
 {std::vector<uint32_t>w;bind(w);write(w,0,0x0d74,7);write(w,0,0x1618,4);write(w,0,0x0d78,12);write(w,0,0x1614,0);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.draws==1&&q.unhandled==0);const auto&d=s.drawCommands()[0];assert(!d.indexed&&d.first==7&&d.count==12&&d.topology==4&&!d.instanceSubsequent);}
 // Real indexed method sequence: index state, First, BeginGl, Count, EndGl.
 {std::vector<uint32_t>w;bind(w);indexState(w);write(w,0,0x17dc,2);write(w,0,0x1618,4);write(w,0,0x17e0,6);write(w,0,0x1614,0);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.draws==1&&q.unhandled==0);const auto&ib=s.indexBuffer(0);assert(ib.addressValid&&ib.limitValid&&ib.sizeValid&&ib.elementSize==IndexElementSize::UInt16);const auto&d=s.drawCommands()[0];assert(d.indexed&&d.first==2&&d.count==6&&d.topology==4&&d.indexElementBytes==2);}
 // Instance-next is a VertexBeginGl flag, not a distinct draw method.
 {std::vector<uint32_t>w;bind(w);write(w,0,0x0d74,1);write(w,0,0x1618,(1u<<26u)|5u);write(w,0,0x0d78,3);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.draws==1&&s.drawCommands()[0].instanceSubsequent);}
 // A count without the corresponding First register must fail transactionally.
 {std::vector<uint32_t>w;bind(w);write(w,0,0x1618,4);write(w,0,0x0d78,3);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(!q.ok&&q.error=="missingDrawArraysFirst"&&s.drawCount()==0&&s.writeCount()==0);}
 {std::vector<uint32_t>w;bind(w);indexState(w);write(w,0,0x1618,4);write(w,0,0x17e0,3);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(!q.ok&&q.error=="missingDrawElementsFirst"&&s.drawCount()==0&&s.writeCount()==0);}
 // Missing VertexBeginGl and invalid primitive are rejected.
 {std::vector<uint32_t>w;bind(w);write(w,0,0x0d74,0);write(w,0,0x0d78,3);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(!q.ok&&q.error=="missingVertexBeginGl");}
 {std::vector<uint32_t>w;bind(w);write(w,0,0x0d74,0);write(w,0,0x1618,15);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(!q.ok&&q.error=="invalidVertexBeginPrimitive");}
 // Zero draw counts are not emitted as draw events.
 {std::vector<uint32_t>w;bind(w);write(w,0,0x0d74,0);write(w,0,0x1618,4);write(w,0,0x0d78,0);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(!q.ok&&q.error=="zeroArrayDrawCount"&&s.drawCount()==0);}
 // The old guessed packed-draw method offsets must not be misdecoded as draws.
 for(uint16_t method : {uint16_t(0x1214),uint16_t(0x1218),uint16_t(0x17e4),uint16_t(0x17e8),uint16_t(0x17ec),uint16_t(0x17f0),uint16_t(0x17f4),uint16_t(0x17f8)}){
  std::vector<uint32_t>w;bind(w);write(w,0,method,0x40050002);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.draws==0&&q.unhandled==1);
 }
 // Index format is the documented U8/U16/U32 enum; other values fail atomically.
 for(uint32_t format : {0u,1u,2u}){std::vector<uint32_t>w;bind(w);indexState(w,0x1100,format);write(w,0,0x17dc,1);write(w,0,0x1618,4);write(w,0,0x17e0,2);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.draws==1&&s.drawCommands()[0].indexElementBytes==(format==0?1u:(format==1?2u:4u)));}
 {std::vector<uint32_t>w;bind(w);indexState(w,0x1100,3);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(!q.ok&&q.error=="invalidIndexElementSize"&&s.writeCount()==0);}
 // Keep the existing conservative index limit boundary behavior.
 for(const auto& item:std::vector<std::pair<uint32_t,bool>>{{0x1007u,false},{0x1008u,false},{0x1009u,true}}){
  std::vector<uint32_t>w;bind(w);indexState(w,item.first,1);write(w,0,0x17dc,1);write(w,0,0x1618,4);write(w,0,0x17e0,3);
  auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(q.ok==item.second);
  if(!item.second)assert(q.error=="indexedDrawExceedsConservativeLimit"&&s.drawCount()==0&&s.writeCount()==0);
 }
 // Invalid object class does not interpret Maxwell B draw methods.
 {std::vector<uint32_t>w;write(w,0,0,0x1234);write(w,0,0x0d74,0);write(w,0,0x1618,4);write(w,0,0x0d78,1);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.unhandled==3&&q.draws==0);}
 // A failed batch leaves previously committed state untouched.
 {std::vector<uint32_t>good;bind(good);write(good,0,0x0d74,2);write(good,0,0x1618,4);write(good,0,0x0d78,5);MaxwellBState s;auto q=s.apply(decode(good));assert(q.ok&&s.drawCount()==1);std::vector<uint32_t>bad;write(bad,0,0x0d78,0);q=s.apply(decode(bad));assert(!q.ok&&s.drawCount()==1&&s.writeCount()==4);}
 // A 257th draw event must reject the whole batch and preserve the previously committed draw/state.
 {std::vector<uint32_t>good;bind(good);write(good,0,0x0d74,2);write(good,0,0x1618,4);write(good,0,0x0d78,5);MaxwellBState s;auto q=s.apply(decode(good));assert(q.ok&&s.drawCount()==1);std::vector<uint32_t>overflow;bind(overflow);write(overflow,0,0x0d74,0);write(overflow,0,0x1618,4);for(size_t i=0;i<MaxwellBState::kMaximumDrawEvents+1;++i)write(overflow,0,0x0d78,1);const auto rejected=s.apply(decode(overflow));assert(!rejected.ok&&rejected.error=="drawEventLimitExceeded");assert(s.drawCount()==1&&s.writeCount()==4&&s.objectClass(0)==kMaxwellBClassId);}
 // One hardware vertex-array namespace: all 16 slots and their inclusive limit IOVAs.
 {std::vector<uint32_t>w;bind(w);write(w,0,0x1cf0,0x1000u|32u);write(w,0,0x1cf4,0x1000u);write(w,0,0x1cf8,0x2000u);write(w,0,0x1cfc,4u);write(w,0,0x18bc,1u);write(w,0,0x1f78,0x1000u);write(w,0,0x1f7c,0x2fffu);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.recognized==8);const auto&v=s.vertexStream(0,15);assert(v.formatValid&&v.enabled&&v.stride==32&&v.addressValid&&v.address==0x100000002000ull&&v.divisorValid&&v.divisor==4&&v.perInstanceValid&&v.perInstance&&v.limitValid&&v.limitAddress==0x100000002fffull); }
 // All 32 attribute descriptors are one contiguous array; attribute 31 is valid.
 {std::vector<uint32_t>w;bind(w);write(w,0,0x11dc,(15u)|(3u<<7u)|(2u<<21u)|(7u<<27u));auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.recognized==2);const auto&a=s.vertexAttribute(0,31);assert(a.valid&&a.bufferId==15&&a.offset==3&&a.componentFormat==2&&a.numericType==7);assert(!s.vertexAttribute(0,32).valid);}
 // The undocumented former B-bank offsets are not decoded as vertex arrays.
 {std::vector<uint32_t>w;bind(w);write(w,0,0x1d00,0x1010u);write(w,0,0x18c0,1u);auto r=decode(w);MaxwellBState s;auto q=s.apply(r);assert(q.ok&&q.unhandled==2&&q.recognized==1);assert(!s.vertexStream(0,0).formatValid);}

 // Immutable Maxwell render snapshots are isolated per subchannel. Updating
 // subchannel 0 after a subchannel 1 draw must not rewrite either prior draw.
 {
  std::vector<uint32_t> w;
  write(w,0,0,0xB197);
  write(w,0,0x0808,1920);
  write(w,0,0x0d74,0); write(w,0,0x1618,4); write(w,0,0x0d78,3);
  write(w,1,0,0xB197);
  write(w,1,0x0808,1280);
  write(w,1,0x0d74,0); write(w,1,0x1618,4); write(w,1,0x0d78,3);
  write(w,0,0x0808,1600);
  write(w,0,0x0d74,0); write(w,0,0x1618,4); write(w,0,0x0d78,3);
  MaxwellBState state;
  MaxwellRenderStateCapture renderState;
  const auto report=state.apply(decode(w),65536,&renderState);
  assert(report.ok&&report.draws==3&&state.drawCount()==3);
  const auto& draws=state.drawCommands();
  assert(draws[0].renderState&&draws[1].renderState&&draws[2].renderState);
  assert(draws[0].renderState->colorTargets[0].width.valid);
  assert(draws[1].renderState->colorTargets[0].width.valid);
  assert(draws[2].renderState->colorTargets[0].width.valid);
  assert(draws[0].renderState->colorTargets[0].width.raw==1920);
  assert(draws[1].renderState->colorTargets[0].width.raw==1280);
  assert(draws[2].renderState->colorTargets[0].width.raw==1600);
 }

 std::cout<<"Maxwell B verified draw-method tests: PASS (18 groups)\\n";
}
