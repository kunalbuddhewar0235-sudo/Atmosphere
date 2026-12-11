#pragma once
#include "guest_address_space.h"
#include "guest_svc_dispatcher.h"
#include <array>
#include <cstddef>
#include <cstdint>
namespace peanuts::cpu {
enum class HorizonSyncSvcId : uint32_t {
    SignalEvent = 0x11,
    ClearEvent = 0x12,
    CloseHandle = 0x16,
    ResetSignal = 0x17,
    WaitSynchronization = 0x18,
    CancelSynchronization = 0x19,
    CreateEvent = 0x45,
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
        InvalidHandle = (114u << 9u) | 1u,
        InvalidPointer = (115u << 9u) | 1u,
        TimedOut = (117u << 9u) | 1u,
        Cancelled = (118u << 9u) | 1u,
        OutOfRange = (119u << 9u) | 1u,
        SessionClosed = (123u << 9u) | 1u,
        InvalidState = (125u << 9u) | 1u,
        TerminationRequested = (59u << 9u) | 1u,
        OutOfHandles = (105u << 9u) | 1u,
        OutOfResource = (103u << 9u) | 1u,
        LimitReached = (132u << 9u) | 1u,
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
        if (!memory.validateWrite(decoded.outIndexAddress, sizeof(int32_t)))
            return DecodeError::InvalidPointer;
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
    static bool validateHandleOutputPointers(
        GuestAddressSpace& memory, uint64_t writeHandleAddress,
        uint64_t readHandleAddress) {
        return memory.validateWrite(writeHandleAddress, sizeof(uint32_t)) &&
               memory.validateWrite(readHandleAddress, sizeof(uint32_t));
    }
    static bool writeHandle(
        GuestAddressSpace& memory, uint64_t address, uint32_t handle) {
        const std::array<uint8_t, sizeof(uint32_t)> bytes{{
            static_cast<uint8_t>(handle), static_cast<uint8_t>(handle >> 8u),
            static_cast<uint8_t>(handle >> 16u), static_cast<uint8_t>(handle >> 24u),
        }};
        return memory.write(address, bytes.data(), bytes.size());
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
    static_assert(static_cast<uint32_t>(Result::OutOfHandles) == 0xD201u);
    static_assert(static_cast<uint32_t>(Result::OutOfResource) == 0xCE01u);
    static_assert(static_cast<uint32_t>(Result::LimitReached) == 0x10801u);
};
} // namespace peanuts::cpu
