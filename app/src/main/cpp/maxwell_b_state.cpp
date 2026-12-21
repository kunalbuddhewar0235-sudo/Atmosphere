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
        auto& s = next.core_.subchannels[w.subchannel];
        ++report.writes;
        const auto registerStatus = peanuts_maxwell_b_state_apply_register_write(
            &next.core_, w.subchannel, w.method, w.value);
        if (registerStatus == PEANUTS_MAXWELL_B_STATE_INVALID_INDEX_ELEMENT_SIZE) {
            report.error = "invalidIndexElementSize"; return report;
        }
        if (registerStatus == PEANUTS_MAXWELL_B_STATE_INVALID_VERTEX_BEGIN_PRIMITIVE) {
            report.error = "invalidVertexBeginPrimitive"; return report;
        }
        if (registerStatus == PEANUTS_MAXWELL_B_STATE_INVALID_METHOD_WRITE ||
            registerStatus == PEANUTS_MAXWELL_B_STATE_INVALID_POINTER) {
            report.error = "invalidMethodWrite"; return report;
        }
        if (registerStatus == PEANUTS_MAXWELL_B_STATE_CLASS_BINDING) {
            ++report.classBindings; ++report.recognized; continue;
        }
        if (registerStatus == PEANUTS_MAXWELL_B_STATE_UNHANDLED) {
            if (!renderWriteRecognized) ++report.unhandled;
            continue;
        }
        if (registerStatus != PEANUTS_MAXWELL_B_STATE_RECOGNIZED) {
            report.error = "invalidMethodWrite"; return report;
        }
        if (w.method != kDrawArraysCount && w.method != kDrawElementsCount) {
            ++report.recognized;
            continue;
        }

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
                for (size_t i = 0; i < vertexInput->vertexStreams.size(); ++i) {
                    vertexInput->vertexStreams[i] = s.vertexArrays[i];
                }
                for (size_t i = 0; i < vertexInput->vertexAttributes.size(); ++i) {
                    vertexInput->vertexAttributes[i] = s.attributes[i];
                }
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
uint16_t MaxwellBState::objectClass(uint8_t c)const{return c<8?core_.subchannels[c].objectClass:0;}
const IndexBufferState& MaxwellBState::indexBuffer(uint8_t c)const{static const IndexBufferState empty{};return c<8?core_.subchannels[c].index:empty;}
const VertexStreamState& MaxwellBState::vertexStream(uint8_t c,uint8_t i)const{static const VertexStreamState empty{};if(c>=8||i>=16)return empty;return subchannels_[c].vertexArrays[i];}
const VertexAttributeState& MaxwellBState::vertexAttribute(uint8_t c,uint8_t i)const{static const VertexAttributeState empty{};if(c>=8||i>=32)return empty;return subchannels_[c].attributes[i];}
void MaxwellBState::clear(){(void)peanuts_maxwell_b_state_clear(&core_);draws_={};drawCount_=0;writeCount_=0;}
void MaxwellBState::clearDrawCommands(){draws_={};drawCount_=0;}
}
