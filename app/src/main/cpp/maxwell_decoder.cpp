#include "maxwell_decoder.h"
#include <algorithm>
#include <limits>
#include <new>

namespace peanuts::maxwell {
DecodeResult decodePushbuffer(const uint32_t* words, size_t wordCount, size_t maxWrites) {
 DecodeResult out;
 if (wordCount && words == nullptr) { out.error="nullInput"; return out; }
 if (wordCount > 1048576u) { out.error="inputLimitExceeded"; return out; }
 // Every emitted method write is backed by at least one input word. Reserve
 // once against that proven bound so repeated vector growth cannot create
 // transient copies of the decoded stream on memory-constrained Android.
 const size_t writeCapacity = std::min(wordCount, maxWrites);
 try {
  out.writes.reserve(writeCapacity);
 } catch (const std::bad_alloc&) {
  out.error="allocationFailure";
  return out;
 }
 size_t cursor=0;
 while (cursor < wordCount) {
  const uint32_t header=words[cursor++];
  const uint8_t opcode=static_cast<uint8_t>(header >> 29);
  const uint8_t subchannel=static_cast<uint8_t>((header >> 13) & 0x7u);
  const uint32_t count=(header >> 16) & 0x1fffu;
  uint32_t method=(header & 0x1fffu) << 2;
  ++out.packets;
  if (opcode == static_cast<uint8_t>(PacketType::Immediate)) {
   if (out.writes.size() >= maxWrites) { out.error="writeLimitExceeded"; return out; }
   out.writes.push_back({subchannel,static_cast<uint16_t>(method),count});
   continue;
  }
  size_t payloadCount=0;
  if (opcode == static_cast<uint8_t>(PacketType::OneIncrement)) payloadCount=1;
  else if (opcode == static_cast<uint8_t>(PacketType::Incrementing) || opcode == static_cast<uint8_t>(PacketType::NonIncrementing)) {
   if (count == 0) { out.error="zeroPayloadCount"; return out; }
   payloadCount=count;
  } else {
   out.error="unsupportedHeaderOpcode";
   return out;
  }
  if (payloadCount > wordCount-cursor) { out.error="truncatedPayload"; return out; }
  if (payloadCount > maxWrites-out.writes.size()) { out.error="writeLimitExceeded"; return out; }
  for (size_t i=0;i<payloadCount;i++) {
   const uint32_t address=opcode == static_cast<uint8_t>(PacketType::Incrementing) ? method + static_cast<uint32_t>(i)*4u : method;
   if (address > 0x7fffu || (address & 3u)) { out.error="methodAddressOverflow"; return out; }
   out.writes.push_back({subchannel,static_cast<uint16_t>(address),words[cursor+i]});
  }
  cursor += payloadCount;
 }
 out.ok=true;
 return out;
}
}
