#pragma once

#include "guest_cpu_adapter_contract.h"
#include "guest_address_space.h"

#include <dynarmic/interface/A64/a64.h>
#include <dynarmic/interface/A64/config.h>
#include <dynarmic/interface/exclusive_monitor.h>

#include <array>
#include <atomic>
#include <cstddef>
#include <optional>
#include <cstdint>
#include <memory>

namespace peanuts::cpu {

class DynarmicA64Adapter final : private Dynarmic::A64::UserCallbacks {
public:
    explicit DynarmicA64Adapter(GuestAddressSpace& memory,
                               Dynarmic::ExclusiveMonitor* globalMonitor = nullptr,
                               size_t processorId = 0);
    ~DynarmicA64Adapter();

    DynarmicA64Adapter(const DynarmicA64Adapter&) = delete;
    DynarmicA64Adapter& operator=(const DynarmicA64Adapter&) = delete;

    bool valid() const;
    bool restoreThread(const A64ThreadState& state);
    bool saveThread(A64ThreadState& state) const;
    bool invalidateCode(uint64_t address, size_t size);
    ExitRecord runSlice(uint64_t guestTickBudget);
    void requestStop();
    void clearExclusiveState();
    uint64_t instructionSynchronizationBarrierCount() const {
        return instructionSynchronizationBarrierCount_.load(std::memory_order_relaxed);
    }

private:
    std::optional<uint32_t> MemoryReadCode(Dynarmic::A64::VAddr address) override;
    uint8_t MemoryRead8(Dynarmic::A64::VAddr address) override;
    uint16_t MemoryRead16(Dynarmic::A64::VAddr address) override;
    uint32_t MemoryRead32(Dynarmic::A64::VAddr address) override;
    uint64_t MemoryRead64(Dynarmic::A64::VAddr address) override;
    Dynarmic::A64::Vector MemoryRead128(Dynarmic::A64::VAddr address) override;
    void MemoryWrite8(Dynarmic::A64::VAddr address, uint8_t value) override;
    void MemoryWrite16(Dynarmic::A64::VAddr address, uint16_t value) override;
    void MemoryWrite32(Dynarmic::A64::VAddr address, uint32_t value) override;
    void MemoryWrite64(Dynarmic::A64::VAddr address, uint64_t value) override;
    void MemoryWrite128(Dynarmic::A64::VAddr address, Dynarmic::A64::Vector value) override;
    bool MemoryWriteExclusive8(Dynarmic::A64::VAddr address, uint8_t value, uint8_t expected) override;
    bool MemoryWriteExclusive16(Dynarmic::A64::VAddr address, uint16_t value, uint16_t expected) override;
    bool MemoryWriteExclusive32(Dynarmic::A64::VAddr address, uint32_t value, uint32_t expected) override;
    bool MemoryWriteExclusive64(Dynarmic::A64::VAddr address, uint64_t value, uint64_t expected) override;
    bool MemoryWriteExclusive128(Dynarmic::A64::VAddr address, Dynarmic::A64::Vector value,
                                 Dynarmic::A64::Vector expected) override;
    void InterpreterFallback(Dynarmic::A64::VAddr pc, size_t instructionCount) override;
    void CallSVC(uint32_t swi) override;
    void ExceptionRaised(Dynarmic::A64::VAddr pc, Dynarmic::A64::Exception exception) override;
    void InstructionSynchronizationBarrierRaised() override;
    void AddTicks(uint64_t ticks) override;
    uint64_t GetTicksRemaining() override;
    uint64_t GetCNTPCT() override;

    void setExit(ExitKind kind, uint64_t pc = 0, uint32_t code = 0, uint64_t address = 0);
    void stopForExit();

    GuestAddressSpace& memory_;
    std::unique_ptr<Dynarmic::ExclusiveMonitor> ownedMonitor_;
    Dynarmic::ExclusiveMonitor* globalMonitor_ = nullptr;
    size_t processorId_ = 0;
    std::unique_ptr<Dynarmic::A64::Jit> jit_;
    SliceBudget budget_;
    ExitRecord exit_{};
    bool running_ = false;
    std::atomic<uint64_t> instructionSynchronizationBarrierCount_{0};
    uint64_t counterBase_ = 0;
    uint64_t tpidrEl0_ = 0;
    uint64_t tpidrroEl0_ = 0;
};

} // namespace peanuts::cpu
