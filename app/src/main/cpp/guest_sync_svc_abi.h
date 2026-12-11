#pragma once
#include "guest_address_space.h"
#include "guest_svc_dispatcher.h"
#include <array>
#include <cstddef>
#include <cstdint>
namespace peanuts::cpu {
enum class HorizonSyncSvcId : uint32_t {
    WaitSynchronization = 0x18,
    CancelSynchronization = 0x19,
};
class GuestSyncSvcAbi {
public:
    static constexpr size_t MaxWaitHandles = 0x40;
    struct WaitCall {
        uint64_t outIndexAddress = 0;
        uint64_t handlesAddress = 0;
        int32_t handleCount = 0;
        int64_t timeoutNs = 0;
        std::array<uint32_t, MaxWaitHandles> handles{};
    };
    enum class DecodeError : uint8_t { None, OutOfRange, InvalidPointer };
    static constexpr uint32_t makeSvcResult(uint32_t description) {
        return (description << 9u) | 1u;
    }
    enum class Result : uint32_t {
        Success = 0,
        InvalidHandle = makeSvcResult(114),
        InvalidPointer = makeSvcResult(115),
        TimedOut = makeSvcResult(117),
        Cancelled = makeSvcResult(118),
        OutOfRange = makeSvcResult(119),
        SessionClosed = makeSvcResult(123),
        InvalidState = makeSvcResult(125),
        TerminationRequested = makeSvcResult(59),
    };
    static DecodeError decodeWaitCall(
        const GuestSvcContext& context, GuestAddressSpace& memory, WaitCall& output) {
        WaitCall decoded{};
        decoded.outIndexAddress = context.x[0];
        decoded.handlesAddress = context.x[1];
        decoded.handleCount = static_cast<int32_t>(static_cast<uint32_t>(context.x[2]));
        decoded.timeoutNs = static_cast<int64_t>(context.x[3]);
        if (decoded.handleCount < 0 ||
            static_cast<size_t>(decoded.handleCount) > MaxWaitHandles) {
            return DecodeError::OutOfRange;
        }
        if (decoded.handleCount > 0) {
            std::array<uint8_t, MaxWaitHandles * sizeof(uint32_t)> bytes{};
            const size_t byteCount = static_cast<size_t>(decoded.handleCount) * sizeof(uint32_t);
            if (!memory.read(decoded.handlesAddress, bytes.data(), byteCount))
                return DecodeError::InvalidPointer;
            for (int32_t i = 0; i < decoded.handleCount; ++i) {
                const size_t offset = static_cast<size_t>(i) * sizeof(uint32_t);
                decoded.handles[static_cast<size_t>(i)] =
                    static_cast<uint32_t>(bytes[offset]) |
                    (static_cast<uint32_t>(bytes[offset + 1]) << 8u) |
                    (static_cast<uint32_t>(bytes[offset + 2]) << 16u) |
                    (static_cast<uint32_t>(bytes[offset + 3]) << 24u);
            }
        }
        output = decoded;
        return DecodeError::None;
    }
    static bool writeWaitIndex(
        GuestAddressSpace& memory, uint64_t outIndexAddress, int32_t index) {
        const uint32_t value = static_cast<uint32_t>(index);
        const std::array<uint8_t, sizeof(uint32_t)> bytes{{
            static_cast<uint8_t>(value), static_cast<uint8_t>(value >> 8u),
            static_cast<uint8_t>(value >> 16u), static_cast<uint8_t>(value >> 24u),
        }};
        return memory.write(outIndexAddress, bytes.data(), bytes.size());
    }
    static constexpr uint32_t decodeCancelHandle(const GuestSvcContext& context) {
        return static_cast<uint32_t>(context.x[0]);
    }
    static constexpr Result normalizeWaitResult(Result result) {
        return result == Result::SessionClosed ? Result::Success : result;
    }
private:
    static_assert(static_cast<uint32_t>(Result::InvalidHandle) == 0xE401u);
    static_assert(static_cast<uint32_t>(Result::InvalidPointer) == 0xE601u);
    static_assert(static_cast<uint32_t>(Result::TimedOut) == 0xEA01u);
    static_assert(static_cast<uint32_t>(Result::Cancelled) == 0xEC01u);
    static_assert(static_cast<uint32_t>(Result::OutOfRange) == 0xEE01u);
    static_assert(static_cast<uint32_t>(Result::SessionClosed) == 0xF601u);
};
} // namespace peanuts::cpu
