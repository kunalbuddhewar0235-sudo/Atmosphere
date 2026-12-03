#include "maxwell_b_state.h"
namespace peanuts::maxwell {
namespace {
constexpr uint16_t kSetObject=0x0000;
constexpr uint16_t kVertexAttributeA=0x1160, kVertexAttributeB=0x11a0;
constexpr uint16_t kDrawArraysFirst=0x1214, kDrawArraysSubsequent=0x1218;
constexpr uint16_t kIndexA=0x17c8, kIndexB=0x17cc, kIndexC=0x17d0, kIndexD=0x17d4, kIndexE=0x17d8, kIndexF=0x17dc;
constexpr uint16_t kDrawIndexCount=0x17e0;
constexpr uint16_t kDrawIndex32First=0x17e4, kDrawIndex16First=0x17e8, kDrawIndex8First=0x17ec;
constexpr uint16_t kDrawIndex32Subsequent=0x17f0, kDrawIndex16Subsequent=0x17f4, kDrawIndex8Subsequent=0x17f8;
constexpr uint16_t kStreamA=0x1c00, kStreamB=0x1d00;
constexpr uint16_t kStreamInstanceA=0x1880, kStreamInstanceB=0x18c0;
bool validTopology(uint8_t t){return t<=14;}
bool decodeDraw(uint32_t value, DrawCommand& out, bool indexed, bool subsequent, uint8_t subchannel, uint8_t indexBytes){
 out.first=value&0xffffu; out.count=(value>>16u)&0xfffu; out.topology=static_cast<uint8_t>(value>>28u);
 out.indexed=indexed; out.instanceSubsequent=subsequent; out.subchannel=subchannel; out.indexElementBytes=indexBytes;
 return out.count>0 && validTopology(out.topology);
}
}
MaxwellBReport MaxwellBState::apply(const DecodeResult& decoded,size_t maxEvents){
 MaxwellBReport report;
 if(!decoded.ok){report.error="decodeResultNotSuccessful";return report;}
 if(decoded.writes.size()>maxEvents){report.error="stateEventLimitExceeded";return report;}
 MaxwellBState next=*this;
 for(const auto& w:decoded.writes){
  if(w.subchannel>7 || w.method>0x7ffcu || (w.method&3u)){report.error="invalidMethodWrite";return report;}
  auto& s=next.subchannels_[w.subchannel];
  ++report.writes;
  if(w.method==kSetObject){s.objectClass=static_cast<uint16_t>(w.value&0xffffu);++report.classBindings;++report.recognized;continue;}
  if(s.objectClass!=kMaxwellBClassId){++report.unhandled;continue;}
  if(w.method>=kVertexAttributeA && w.method<kVertexAttributeA+16u*4u){
   const auto i=static_cast<size_t>((w.method-kVertexAttributeA)/4u);auto& a=s.attributesA[i];
   a.stream=static_cast<uint8_t>(w.value&0x1fu);a.active=((w.value>>6u)&1u)==0;a.offset=static_cast<uint16_t>((w.value>>7u)&0x3fffu);
   a.componentFormat=static_cast<uint8_t>((w.value>>21u)&0x3fu);a.numericType=static_cast<uint8_t>((w.value>>27u)&0x7u);a.swapRedBlue=((w.value>>31u)&1u)!=0;a.valid=true;++report.recognized;continue;
  }
  if(w.method>=kVertexAttributeB && w.method<kVertexAttributeB+16u*4u){
   const auto i=static_cast<size_t>((w.method-kVertexAttributeB)/4u);auto& a=s.attributesB[i];
   a.stream=static_cast<uint8_t>(w.value&0x1fu);a.active=((w.value>>6u)&1u)==0;a.offset=static_cast<uint16_t>((w.value>>7u)&0x3fffu);
   a.componentFormat=static_cast<uint8_t>((w.value>>21u)&0x3fu);a.numericType=static_cast<uint8_t>((w.value>>27u)&0x7u);a.swapRedBlue=((w.value>>31u)&1u)!=0;a.valid=true;++report.recognized;continue;
  }
  if(w.method>=kStreamA && w.method<kStreamA+16u*16u){
   const uint16_t rel=static_cast<uint16_t>(w.method-kStreamA);const uint8_t i=static_cast<uint8_t>(rel/16u);const uint16_t slot=rel%16u;auto& v=s.streamsA[i];
   if(slot==0){v.stride=w.value&0xfffu;v.enabled=((w.value>>12u)&1u)!=0;v.formatValid=true;}
   else if(slot==4){v.address=(v.address&0xffffffffull)|(static_cast<uint64_t>(w.value&0xffu)<<32u);v.addressUpperValid=true;v.addressValid=v.addressUpperValid&&v.addressLowerValid;}
   else if(slot==8){v.address=(v.address&0xff00000000ull)|w.value;v.addressLowerValid=true;v.addressValid=v.addressUpperValid&&v.addressLowerValid;}
   else if(slot==12){v.frequency=w.value;v.frequencyValid=true;}else{++report.unhandled;continue;}
   ++report.recognized;continue;
  }
  if(w.method>=kStreamB && w.method<kStreamB+16u*16u){
   const uint16_t rel=static_cast<uint16_t>(w.method-kStreamB);const uint8_t i=static_cast<uint8_t>(rel/16u);const uint16_t slot=rel%16u;auto& v=s.streamsB[i];
   if(slot==0){v.stride=w.value&0xfffu;v.enabled=((w.value>>12u)&1u)!=0;v.formatValid=true;}
   else if(slot==4){v.address=(v.address&0xffffffffull)|(static_cast<uint64_t>(w.value&0xffu)<<32u);v.addressUpperValid=true;v.addressValid=v.addressUpperValid&&v.addressLowerValid;}
   else if(slot==8){v.address=(v.address&0xff00000000ull)|w.value;v.addressLowerValid=true;v.addressValid=v.addressUpperValid&&v.addressLowerValid;}
   else if(slot==12){v.frequency=w.value;v.frequencyValid=true;}else{++report.unhandled;continue;}
   ++report.recognized;continue;
  }
  if(w.method>=kStreamInstanceA && w.method<kStreamInstanceA+16u*4u){auto& v=s.streamsA[(w.method-kStreamInstanceA)/4u];v.instanced=(w.value&1u)!=0;v.instanceRateValid=true;++report.recognized;continue;}
  if(w.method>=kStreamInstanceB && w.method<kStreamInstanceB+16u*4u){auto& v=s.streamsB[(w.method-kStreamInstanceB)/4u];v.instanced=(w.value&1u)!=0;v.instanceRateValid=true;++report.recognized;continue;}
  auto& ib=s.index;
  if(w.method==kIndexA){ib.address=(ib.address&0xffffffffull)|(static_cast<uint64_t>(w.value&0xffu)<<32u);ib.addressUpperValid=true;ib.addressValid=ib.addressUpperValid&&ib.addressLowerValid;++report.recognized;continue;}
  if(w.method==kIndexB){ib.address=(ib.address&0xff00000000ull)|w.value;ib.addressLowerValid=true;ib.addressValid=ib.addressUpperValid&&ib.addressLowerValid;++report.recognized;continue;}
  if(w.method==kIndexC){ib.limitAddress=(ib.limitAddress&0xffffffffull)|(static_cast<uint64_t>(w.value&0xffu)<<32u);ib.limitUpperValid=true;ib.limitValid=ib.limitUpperValid&&ib.limitLowerValid;++report.recognized;continue;}
  if(w.method==kIndexD){ib.limitAddress=(ib.limitAddress&0xff00000000ull)|w.value;ib.limitLowerValid=true;ib.limitValid=ib.limitUpperValid&&ib.limitLowerValid;++report.recognized;continue;}
  if(w.method==kIndexE){const uint32_t size=w.value&3u;if(size>2u){report.error="invalidIndexElementSize";return report;}ib.elementSize=static_cast<IndexElementSize>(size);ib.sizeValid=true;++report.recognized;continue;}
  if(w.method==kIndexF){ib.first=w.value;ib.firstValid=true;++report.recognized;continue;}
  DrawCommand draw;
  if(w.method==kDrawArraysFirst||w.method==kDrawArraysSubsequent){
   const bool subsequent=w.method==kDrawArraysSubsequent;
   if(!decodeDraw(w.value,draw,false,subsequent,w.subchannel,0)){report.error="invalidArrayDraw";return report;}
   if(next.drawCount_>=next.draws_.size()){report.error="drawEventLimitExceeded";return report;}
   next.draws_[next.drawCount_++]=draw;++report.draws;++report.recognized;continue;
  }
  const bool indexedFirst=w.method==kDrawIndex32First||w.method==kDrawIndex16First||w.method==kDrawIndex8First;
  const bool indexedSubsequent=w.method==kDrawIndex32Subsequent||w.method==kDrawIndex16Subsequent||w.method==kDrawIndex8Subsequent;
  if(indexedFirst||indexedSubsequent){
   if(!ib.addressValid||!ib.limitValid||!ib.sizeValid){report.error="incompleteIndexBufferState";return report;}
   const uint8_t bytes=(w.method==kDrawIndex32First||w.method==kDrawIndex32Subsequent)?4u:((w.method==kDrawIndex16First||w.method==kDrawIndex16Subsequent)?2u:1u);
   const auto expected=static_cast<uint8_t>(ib.elementSize)==2u?4u:(static_cast<uint8_t>(ib.elementSize)==1u?2u:1u);
   if(bytes!=expected){report.error="indexDrawElementSizeMismatch";return report;}
   if(!decodeDraw(w.value,draw,true,indexedSubsequent,w.subchannel,bytes)){report.error="invalidIndexedDraw";return report;}
   const uint64_t start=ib.address+static_cast<uint64_t>(draw.first)*bytes;
   const uint64_t end=start+static_cast<uint64_t>(draw.count)*bytes;
   if(start<ib.address||end<start){report.error="indexedDrawArithmeticOverflow";return report;}
   // NVIDIA's class header defines LIMIT_ADDRESS but not its inclusive/exclusive
   // convention. Retain the strict conservative bound until that is established.
   if(end>=ib.limitAddress){report.error="indexedDrawExceedsConservativeLimit";return report;}
   if(next.drawCount_>=next.draws_.size()){report.error="drawEventLimitExceeded";return report;}
   next.draws_[next.drawCount_++]=draw;++report.draws;++report.recognized;continue;
  }
  // 0x17e0 is DRAW_INDEX_BUFFER with a 32-bit COUNT field, not a vertex draw
  // packet with the 0x17e4/0x17e8/0x17ec topology encoding. Keep it explicit
  // and unsupported rather than decoding it using the wrong layout.
  if(w.method==kDrawIndexCount){++report.unhandled;continue;}
  ++report.unhandled;
 }
 next.writeCount_+=report.writes;*this=next;report.ok=true;return report;
}
uint16_t MaxwellBState::objectClass(uint8_t c)const{return c<8?subchannels_[c].objectClass:0;}
const IndexBufferState& MaxwellBState::indexBuffer(uint8_t c)const{static const IndexBufferState empty{};return c<8?subchannels_[c].index:empty;}
const VertexStreamState& MaxwellBState::vertexStream(uint8_t c,bool b,uint8_t i)const{static const VertexStreamState empty{};if(c>=8||i>=16)return empty;return b?subchannels_[c].streamsB[i]:subchannels_[c].streamsA[i];}
const VertexAttributeState& MaxwellBState::vertexAttribute(uint8_t c,bool b,uint8_t i)const{static const VertexAttributeState empty{};if(c>=8||i>=16)return empty;return b?subchannels_[c].attributesB[i]:subchannels_[c].attributesA[i];}
void MaxwellBState::clear(){subchannels_={};draws_={};drawCount_=0;writeCount_=0;}
void MaxwellBState::clearDrawCommands(){draws_={};drawCount_=0;}
}
