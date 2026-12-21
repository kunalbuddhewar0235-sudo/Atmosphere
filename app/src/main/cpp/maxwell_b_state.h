#pragma once
#include "maxwell_decoder.h"
#include "maxwell_render_state_capture.h"
#include "peanuts_rust_core_ffi.h"
#include <array>
#include <cstddef>
#include <cstdint>
#include <memory>
#include <string>
namespace peanuts::maxwell {
constexpr uint16_t kMaxwellBClassId = 0xB197;
using IndexElementSize = PeanutsMaxwellIndexElementSize;
using IndexBufferState = PeanutsMaxwellIndexBufferState;
using VertexStreamState = PeanutsMaxwellVertexStreamState;
using VertexAttributeState = PeanutsMaxwellVertexAttributeState;
struct DrawVertexInputSnapshot {
 std::array<VertexStreamState,16> vertexStreams{};
 std::array<VertexAttributeState,32> vertexAttributes{};
};
struct DrawCommand {
 bool indexed=false;
 bool instanceSubsequent=false;
 uint32_t first=0, count=0;
 uint8_t topology=0, indexElementBytes=0;
 uint8_t subchannel=0;
 // Snapshot index mapping at the draw trigger so later register writes cannot
 // retroactively change an earlier draw's source allocation.
 uint64_t indexGpuAddress=0, indexLimitAddress=0;
 // Vertex fetch state is captured at the draw trigger. Register writes later
 // in the same pushbuffer batch must not retroactively alter this draw.
 std::shared_ptr<const DrawVertexInputSnapshot> vertexInput;
 // Render state is captured at this exact draw trigger, not at batch end.
 std::shared_ptr<const MaxwellRenderStateSnapshot> renderState;
};
struct MaxwellBReport {
 bool ok=false;
 std::string error;
 size_t writes=0, recognized=0, unhandled=0, classBindings=0, draws=0;
 size_t renderStateWrites=0;
};
class MaxwellBState {
public:
 static constexpr size_t kMaximumDrawEvents = 256;
 MaxwellBReport apply(const DecodeResult& decoded, size_t maxEvents=65536,
                      MaxwellRenderStateCapture* renderState=nullptr);
 uint16_t objectClass(uint8_t subchannel) const;
 const IndexBufferState& indexBuffer(uint8_t subchannel) const;
 const VertexStreamState& vertexStream(uint8_t subchannel, uint8_t bufferId) const;
 const VertexAttributeState& vertexAttribute(uint8_t subchannel, uint8_t attribute) const;
 const std::array<DrawCommand,256>& drawCommands() const { return draws_; }
 size_t drawCount() const { return drawCount_; }
 size_t writeCount() const { return writeCount_; }
 void clear();
 void clearDrawCommands();
private:
 PeanutsMaxwellBStateCore core_{};
 std::array<DrawCommand,kMaximumDrawEvents> draws_{};
 size_t drawCount_=0, writeCount_=0;
};
}
