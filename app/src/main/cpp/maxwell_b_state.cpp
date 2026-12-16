#include "maxwell_b_state.h"
#include <limits>
#include <new>

namespace peanuts::maxwell {
namespace {
constexpr uint16_t kSetObject = 0x0000;
constexpr uint16_t kVertexAttributes = 0x1160;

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
constexpr uint16_t kVertexArray = 0x1c00;
constexpr uint16_t kVertexArrayPerInstance = 0x1880;
constexpr uint16_t kVertexArrayLimit = 0x1f00;

bool validTopology(uint32_t primitive) { return primitive <= 14u; }
}
MaxwellBReport MaxwellBState::apply(const DecodeResult& decoded, size_t maxEvents,
                                    MaxwellRenderStateCapture* renderState) {
    MaxwellBReport report;
    if (!decoded.ok) { report.error = "decodeResultNotSuccessful"; return report; }
    if (decoded.writes.size() > maxEvents) { report.error = "stateEventLimitExceeded"; return report; }

    // Apply transactionally: a malformed draw must not partially commit state.
    MaxwellBState next = *this;
    MaxwellRenderStateCapture nextRenderState = renderState
        ? *renderState : MaxwellRenderStateCapture{};
    for (const auto& w : decoded.writes) {
        if (w.subchannel > 7 || w.method > 0x7ffcu || (w.method & 3u)) {
            report.error = "invalidMethodWrite"; return report;
        }
        bool renderWriteRecognized = false;
        if (renderState) {
            const auto captured = nextRenderState.applyWrite(w);
            if (!captured.ok) { report.error = captured.error; return report; }
            renderWriteRecognized = captured.recognizedRenderWrites != 0;
            report.renderStateWrites += captured.recognizedRenderWrites;
        }
        auto& s = next.subchannels_[w.subchannel];
        ++report.writes;
        if (w.method == kSetObject) {
            s.objectClass = static_cast<uint16_t>(w.value & 0xffffu);
            ++report.classBindings; ++report.recognized; continue;
        }
        if (s.objectClass != kMaxwellBClassId) {
            if (!renderWriteRecognized) ++report.unhandled;
            continue;
        }

        if (w.method >= kVertexAttributes && w.method < kVertexAttributes + 32u * 4u) {
            const auto i = static_cast<size_t>((w.method-kVertexAttributes)/4u);
            auto& a=s.attributes[i];
            a.bufferId=static_cast<uint8_t>(w.value&0x1fu);
            a.active=((w.value>>6u)&1u)==0;
            a.offset=static_cast<uint16_t>((w.value>>7u)&0x3fffu);
            a.componentFormat=static_cast<uint8_t>((w.value>>21u)&0x3fu);
            a.numericType=static_cast<uint8_t>((w.value>>27u)&0x7u);
            a.swapRedBlue=((w.value>>31u)&1u)!=0; a.valid=true; ++report.recognized; continue;
        }
        if (w.method >= kVertexArray && w.method < kVertexArray + 16u * 16u) {
            const uint16_t rel=static_cast<uint16_t>(w.method-kVertexArray);
            const uint8_t i=static_cast<uint8_t>(rel/16u);
            const uint16_t slot=rel%16u;
            auto& v=s.vertexArrays[i];
            if(slot==0){v.stride=w.value&0xfffu;v.enabled=((w.value>>12u)&1u)!=0;v.formatValid=true;}
            else if(slot==4){v.address=(v.address&0xffffffffull)|(static_cast<uint64_t>(w.value)<<32u);v.addressUpperValid=true;v.addressValid=v.addressUpperValid&&v.addressLowerValid;}
            else if(slot==8){v.address=(v.address&0xffffffff00000000ull)|w.value;v.addressLowerValid=true;v.addressValid=v.addressUpperValid&&v.addressLowerValid;}
            else if(slot==12){v.divisor=w.value;v.divisorValid=true;}
            ++report.recognized;continue;
        }
        if(w.method>=kVertexArrayPerInstance && w.method<kVertexArrayPerInstance+16u*4u){
            auto&v=s.vertexArrays[(w.method-kVertexArrayPerInstance)/4u];
            v.perInstance=(w.value&1u)!=0;v.perInstanceValid=true;++report.recognized;continue;
        }
        // VertexArrayLimit is an IOVA array: each entry is two words, high then low.
        if(w.method>=kVertexArrayLimit && w.method<kVertexArrayLimit+16u*8u){
            const uint16_t rel=static_cast<uint16_t>(w.method-kVertexArrayLimit);
            const uint8_t i=static_cast<uint8_t>(rel/8u);
            const uint16_t slot=rel%8u;
            auto&v=s.vertexArrays[i];
            if(slot==0){v.limitAddress=(v.limitAddress&0xffffffffull)|(static_cast<uint64_t>(w.value)<<32u);v.limitUpperValid=true;v.limitValid=v.limitUpperValid&&v.limitLowerValid;}
            else if(slot==4){v.limitAddress=(v.limitAddress&0xffffffff00000000ull)|w.value;v.limitLowerValid=true;v.limitValid=v.limitUpperValid&&v.limitLowerValid;}
            else {++report.unhandled;continue;}
            ++report.recognized;continue;
        }

        auto& ib=s.index;
        if(w.method==kIndexArrayStart){ib.address=(ib.address&0xffffffffull)|(static_cast<uint64_t>(w.value&0xffu)<<32u);ib.addressUpperValid=true;ib.addressValid=ib.addressUpperValid&&ib.addressLowerValid;++report.recognized;continue;}
        if(w.method==kIndexArrayStart+4u){ib.address=(ib.address&0xffffffff00000000ull)|w.value;ib.addressLowerValid=true;ib.addressValid=ib.addressUpperValid&&ib.addressLowerValid;++report.recognized;continue;}
        if(w.method==kIndexArrayLimit){ib.limitAddress=(ib.limitAddress&0xffffffffull)|(static_cast<uint64_t>(w.value&0xffu)<<32u);ib.limitUpperValid=true;ib.limitValid=ib.limitUpperValid&&ib.limitLowerValid;++report.recognized;continue;}
        if(w.method==kIndexArrayLimit+4u){ib.limitAddress=(ib.limitAddress&0xffffffff00000000ull)|w.value;ib.limitLowerValid=true;ib.limitValid=ib.limitUpperValid&&ib.limitLowerValid;++report.recognized;continue;}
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
                draw.indexGpuAddress=ib.address;
                draw.indexLimitAddress=ib.limitAddress;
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
            // A draw consumes the vertex-input registers as they exist at its
            // trigger point, not the final values after the whole batch.
            try {
                auto vertexInput = std::make_shared<DrawVertexInputSnapshot>();
                vertexInput->vertexStreams = s.vertexArrays;
                vertexInput->vertexAttributes = s.attributes;
                draw.vertexInput = std::move(vertexInput);
                if (renderState) {
                    draw.renderState = std::make_shared<const MaxwellRenderStateSnapshot>(
                        nextRenderState.snapshot(w.subchannel));
                }
            } catch (const std::bad_alloc&) {
                report.error = "drawStateSnapshotAllocationFailed";
                return report;
            }
            next.draws_[next.drawCount_++]=std::move(draw);++report.draws;++report.recognized;continue;
        }
        if (!renderWriteRecognized) ++report.unhandled;
    }
    next.writeCount_+=report.writes;
    *this=next;
    if (renderState) *renderState = nextRenderState;
    report.ok=true;
    return report;
}
uint16_t MaxwellBState::objectClass(uint8_t c)const{return c<8?subchannels_[c].objectClass:0;}
const IndexBufferState& MaxwellBState::indexBuffer(uint8_t c)const{static const IndexBufferState empty{};return c<8?subchannels_[c].index:empty;}
const VertexStreamState& MaxwellBState::vertexStream(uint8_t c,uint8_t i)const{static const VertexStreamState empty{};if(c>=8||i>=16)return empty;return subchannels_[c].vertexArrays[i];}
const VertexAttributeState& MaxwellBState::vertexAttribute(uint8_t c,uint8_t i)const{static const VertexAttributeState empty{};if(c>=8||i>=32)return empty;return subchannels_[c].attributes[i];}
void MaxwellBState::clear(){subchannels_={};draws_={};drawCount_=0;writeCount_=0;}
void MaxwellBState::clearDrawCommands(){draws_={};drawCount_=0;}
}
