#include "maxwell_b_state.h"
#include <limits>

namespace peanuts::maxwell {
namespace {
constexpr uint16_t kSetObject = 0x0000;
constexpr uint16_t kVertexAttributeA = 0x1160, kVertexAttributeB = 0x11a0;

// Maxwell B method indices from the public Switch deko3d engine definition,
// converted to this project's byte-addressed method convention (index * 4).
constexpr uint16_t kVertexEndGl = 0x1614;       // method 0x585
constexpr uint16_t kVertexBeginGl = 0x1618;     // method 0x586
constexpr uint16_t kDrawArraysFirst = 0x0d74;   // method 0x35d
constexpr uint16_t kDrawArraysCount = 0x0d78;   // method 0x35e
constexpr uint16_t kIndexArrayStart = 0x17c8;   // method 0x5f2
constexpr uint16_t kIndexArrayLimit = 0x17d0;   // method 0x5f4
constexpr uint16_t kIndexArrayFormat = 0x17d8;  // method 0x5f6
constexpr uint16_t kDrawElementsFirst = 0x17dc; // method 0x5f7
constexpr uint16_t kDrawElementsCount = 0x17e0;// method 0x5f8
constexpr uint16_t kStreamA = 0x1c00, kStreamB = 0x1d00;
constexpr uint16_t kStreamInstanceA = 0x1880, kStreamInstanceB = 0x18c0;

bool validTopology(uint32_t primitive) { return primitive <= 14u; }
}
MaxwellBReport MaxwellBState::apply(const DecodeResult& decoded, size_t maxEvents) {
    MaxwellBReport report;
    if (!decoded.ok) { report.error = "decodeResultNotSuccessful"; return report; }
    if (decoded.writes.size() > maxEvents) { report.error = "stateEventLimitExceeded"; return report; }

    // Apply transactionally: a malformed draw must not partially commit state.
    MaxwellBState next = *this;
    for (const auto& w : decoded.writes) {
        if (w.subchannel > 7 || w.method > 0x7ffcu || (w.method & 3u)) {
            report.error = "invalidMethodWrite"; return report;
        }
        auto& s = next.subchannels_[w.subchannel];
        ++report.writes;
        if (w.method == kSetObject) {
            s.objectClass = static_cast<uint16_t>(w.value & 0xffffu);
            ++report.classBindings; ++report.recognized; continue;
        }
        if (s.objectClass != kMaxwellBClassId) { ++report.unhandled; continue; }

        if (w.method >= kVertexAttributeA && w.method < kVertexAttributeA + 16u * 4u) {
            const auto i = static_cast<size_t>((w.method-kVertexAttributeA)/4u); auto& a=s.attributesA[i];
            a.stream=static_cast<uint8_t>(w.value&0x1fu); a.active=((w.value>>6u)&1u)==0;
            a.offset=static_cast<uint16_t>((w.value>>7u)&0x3fffu);
            a.componentFormat=static_cast<uint8_t>((w.value>>21u)&0x3fu);
            a.numericType=static_cast<uint8_t>((w.value>>27u)&0x7u);
            a.swapRedBlue=((w.value>>31u)&1u)!=0; a.valid=true; ++report.recognized; continue;
        }
        if (w.method >= kVertexAttributeB && w.method < kVertexAttributeB + 16u * 4u) {
            const auto i=static_cast<size_t>((w.method-kVertexAttributeB)/4u); auto& a=s.attributesB[i];
            a.stream=static_cast<uint8_t>(w.value&0x1fu); a.active=((w.value>>6u)&1u)==0;
            a.offset=static_cast<uint16_t>((w.value>>7u)&0x3fffu);
            a.componentFormat=static_cast<uint8_t>((w.value>>21u)&0x3fu);
            a.numericType=static_cast<uint8_t>((w.value>>27u)&0x7u);
            a.swapRedBlue=((w.value>>31u)&1u)!=0; a.valid=true; ++report.recognized; continue;
        }
        if (w.method >= kStreamA && w.method < kStreamA + 16u * 16u) {
            const uint16_t rel=static_cast<uint16_t>(w.method-kStreamA);
            const uint8_t i=static_cast<uint8_t>(rel/16u); const uint16_t slot=rel%16u; auto& v=s.streamsA[i];
            if(slot==0){v.stride=w.value&0xfffu;v.enabled=((w.value>>12u)&1u)!=0;v.formatValid=true;}
            else if(slot==4){v.address=(v.address&0xffffffffull)|(static_cast<uint64_t>(w.value&0xffu)<<32u);v.addressUpperValid=true;v.addressValid=v.addressUpperValid&&v.addressLowerValid;}
            else if(slot==8){v.address=(v.address&0xff00000000ull)|w.value;v.addressLowerValid=true;v.addressValid=v.addressUpperValid&&v.addressLowerValid;}
            else if(slot==12){v.frequency=w.value;v.frequencyValid=true;}
            else {++report.unhandled;continue;}
            ++report.recognized;continue;
        }
        if (w.method >= kStreamB && w.method < kStreamB + 16u * 16u) {
            const uint16_t rel=static_cast<uint16_t>(w.method-kStreamB);
            const uint8_t i=static_cast<uint8_t>(rel/16u); const uint16_t slot=rel%16u; auto& v=s.streamsB[i];
            if(slot==0){v.stride=w.value&0xfffu;v.enabled=((w.value>>12u)&1u)!=0;v.formatValid=true;}
            else if(slot==4){v.address=(v.address&0xffffffffull)|(static_cast<uint64_t>(w.value&0xffu)<<32u);v.addressUpperValid=true;v.addressValid=v.addressUpperValid&&v.addressLowerValid;}
            else if(slot==8){v.address=(v.address&0xff00000000ull)|w.value;v.addressLowerValid=true;v.addressValid=v.addressUpperValid&&v.addressLowerValid;}
            else if(slot==12){v.frequency=w.value;v.frequencyValid=true;}
            else {++report.unhandled;continue;}
            ++report.recognized;continue;
        }
        if(w.method>=kStreamInstanceA && w.method<kStreamInstanceA+16u*4u){auto&v=s.streamsA[(w.method-kStreamInstanceA)/4u];v.instanced=(w.value&1u)!=0;v.instanceRateValid=true;++report.recognized;continue;}
        if(w.method>=kStreamInstanceB && w.method<kStreamInstanceB+16u*4u){auto&v=s.streamsB[(w.method-kStreamInstanceB)/4u];v.instanced=(w.value&1u)!=0;v.instanceRateValid=true;++report.recognized;continue;}

        auto& ib=s.index;
        if(w.method==kIndexArrayStart){ib.address=(ib.address&0xffffffffull)|(static_cast<uint64_t>(w.value&0xffu)<<32u);ib.addressUpperValid=true;ib.addressValid=ib.addressUpperValid&&ib.addressLowerValid;++report.recognized;continue;}
        if(w.method==kIndexArrayStart+4u){ib.address=(ib.address&0xff00000000ull)|w.value;ib.addressLowerValid=true;ib.addressValid=ib.addressUpperValid&&ib.addressLowerValid;++report.recognized;continue;}
        if(w.method==kIndexArrayLimit){ib.limitAddress=(ib.limitAddress&0xffffffffull)|(static_cast<uint64_t>(w.value&0xffu)<<32u);ib.limitUpperValid=true;ib.limitValid=ib.limitUpperValid&&ib.limitLowerValid;++report.recognized;continue;}
        if(w.method==kIndexArrayLimit+4u){ib.limitAddress=(ib.limitAddress&0xff00000000ull)|w.value;ib.limitLowerValid=true;ib.limitValid=ib.limitUpperValid&&ib.limitLowerValid;++report.recognized;continue;}
        if(w.method==kIndexArrayFormat){
            if(w.value>2u){report.error="invalidIndexElementSize";return report;}
            ib.elementSize=static_cast<IndexElementSize>(w.value);ib.sizeValid=true;++report.recognized;continue;
        }

        // VertexBeginGl carries the primitive and instance-continuation flags.
        // The draw count method is the actual draw trigger; its value is count
        // only, not a packed {topology,count,first} structure.
        if(w.method==kVertexBeginGl){
            const uint32_t primitive=w.value&0xffffu;
            if(!validTopology(primitive)){report.error="invalidVertexBeginPrimitive";return report;}
            s.vertexBeginValue=w.value;s.vertexBeginValid=true;++report.recognized;continue;
        }
        if(w.method==kVertexEndGl){++report.recognized;continue;}
        if(w.method==kDrawArraysFirst){s.drawArraysFirst=w.value;s.drawArraysFirstValid=true;++report.recognized;continue;}
        if(w.method==kDrawElementsFirst){s.drawElementsFirst=w.value;s.drawElementsFirstValid=true;++report.recognized;continue;}

        if(w.method==kDrawArraysCount || w.method==kDrawElementsCount){
            const bool indexed=w.method==kDrawElementsCount;
            if(w.value==0){report.error=indexed?"zeroIndexedDrawCount":"zeroArrayDrawCount";return report;}
            if(!s.vertexBeginValid){report.error="missingVertexBeginGl";return report;}
            if(indexed){
                if(!s.drawElementsFirstValid){report.error="missingDrawElementsFirst";return report;}
                if(!ib.addressValid||!ib.limitValid||!ib.sizeValid){report.error="incompleteIndexBufferState";return report;}
            } else if(!s.drawArraysFirstValid){report.error="missingDrawArraysFirst";return report;}

            DrawCommand draw{};
            draw.indexed=indexed;
            draw.first=indexed?s.drawElementsFirst:s.drawArraysFirst;
            draw.count=w.value;
            draw.topology=static_cast<uint8_t>(s.vertexBeginValue&0xffffu);
            draw.instanceSubsequent=((s.vertexBeginValue>>26u)&1u)!=0;
            draw.subchannel=w.subchannel;
            if(indexed){
                draw.indexElementBytes=ib.elementSize==IndexElementSize::UInt32?4u:
                    (ib.elementSize==IndexElementSize::UInt16?2u:1u);
                const uint64_t firstByte=static_cast<uint64_t>(draw.first)*draw.indexElementBytes;
                const uint64_t readBytes=static_cast<uint64_t>(draw.count)*draw.indexElementBytes;
                if(firstByte>std::numeric_limits<uint64_t>::max()-ib.address){report.error="indexedDrawArithmeticOverflow";return report;}
                const uint64_t start=ib.address+firstByte;
                if(readBytes>std::numeric_limits<uint64_t>::max()-start){report.error="indexedDrawArithmeticOverflow";return report;}
                const uint64_t end=start+readBytes;
                // LIMIT_ADDRESS inclusivity remains unresolved; retain the
                // existing conservative strict boundary rather than guessing.
                if(start<ib.address||end>=ib.limitAddress){report.error="indexedDrawExceedsConservativeLimit";return report;}
            }
            if(next.drawCount_>=next.draws_.size()){report.error="drawEventLimitExceeded";return report;}
            next.draws_[next.drawCount_++]=draw;++report.draws;++report.recognized;continue;
        }
        ++report.unhandled;
    }
    next.writeCount_+=report.writes; *this=next; report.ok=true; return report;
}
uint16_t MaxwellBState::objectClass(uint8_t c)const{return c<8?subchannels_[c].objectClass:0;}
const IndexBufferState& MaxwellBState::indexBuffer(uint8_t c)const{static const IndexBufferState empty{};return c<8?subchannels_[c].index:empty;}
const VertexStreamState& MaxwellBState::vertexStream(uint8_t c,bool b,uint8_t i)const{static const VertexStreamState empty{};if(c>=8||i>=16)return empty;return b?subchannels_[c].streamsB[i]:subchannels_[c].streamsA[i];}
const VertexAttributeState& MaxwellBState::vertexAttribute(uint8_t c,bool b,uint8_t i)const{static const VertexAttributeState empty{};if(c>=8||i>=16)return empty;return b?subchannels_[c].attributesB[i]:subchannels_[c].attributesA[i];}
void MaxwellBState::clear(){subchannels_={};draws_={};drawCount_=0;writeCount_=0;}
void MaxwellBState::clearDrawCommands(){draws_={};drawCount_=0;}
}
