#include "dynarmic_a64_adapter.h"

#include <algorithm>
#include <array>
#include <limits>

namespace peanuts::cpu {
namespace {

template <typename T>
T decodeLittleEndian(const uint8_t* bytes) {
    T value = 0;
    for (size_t i = 0; i < sizeof(T); ++i) {
        value |= static_cast<T>(bytes[i]) << (i * 8);
    }
    return value;
}

template <typename T>
void encodeLittleEndian(T value, uint8_t* bytes) {
    for (size_t i = 0; i < sizeof(T); ++i) {
        bytes[i] = static_cast<uint8_t>((value >> (i * 8)) & 0xffu);
    }
}

} // namespace

DynarmicA64Adapter::DynarmicA64Adapter(GuestAddressSpace& memory,
                                         Dynarmic::ExclusiveMonitor* globalMonitor,
                                         size_t processorId)
    : memory_(memory), processorId_(processorId) {
    if (globalMonitor == nullptr) {
        ownedMonitor_ = std::make_unique<Dynarmic::ExclusiveMonitor>(1);
        globalMonitor_ = ownedMonitor_.get();
        processorId_ = 0;
    } else {
        globalMonitor_ = globalMonitor;
    }
    Dynarmic::A64::UserConfig config{};
    config.callbacks = this;
    config.global_monitor = globalMonitor_;
    config.processor_id = processorId_;
    config.check_halt_on_memory_access = true;
    config.enable_cycle_counting = true;
    config.hook_isb = true;
    config.tpidr_el0 = &tpidrEl0_;
    config.tpidrro_el0 = &tpidrroEl0_;
    jit_ = std::make_unique<Dynarmic::A64::Jit>(config);
}

DynarmicA64Adapter::~DynarmicA64Adapter() = default;

bool DynarmicA64Adapter::valid() const {
    return static_cast<bool>(jit_);
}

bool DynarmicA64Adapter::restoreThread(const A64ThreadState& state) {
    if (!jit_ || running_) return false;
    std::array<uint64_t, 31> registers{};
    std::array<Dynarmic::A64::Vector, 32> vectors{};
    std::copy(std::begin(state.x), std::end(state.x), registers.begin());
    for (size_t i = 0; i < vectors.size(); ++i) {
        vectors[i] = {state.q[i][0], state.q[i][1]};
    }
    tpidrEl0_ = state.tpidrEl0;
    tpidrroEl0_ = state.tpidrroEl0;
    jit_->SetRegisters(registers);
    jit_->SetVectors(vectors);
    jit_->SetPC(state.pc);
    jit_->SetSP(state.sp);
    jit_->SetPstate(state.pstate);
    jit_->SetFpcr(state.fpcr);
    jit_->SetFpsr(state.fpsr);
    exit_ = {};
    return true;
}

bool DynarmicA64Adapter::saveThread(A64ThreadState& state) const {
    if (!jit_ || running_) return false;
    const auto registers = jit_->GetRegisters();
    const auto vectors = jit_->GetVectors();
    std::copy(registers.begin(), registers.end(), std::begin(state.x));
    for (size_t i = 0; i < vectors.size(); ++i) {
        state.q[i][0] = vectors[i][0];
        state.q[i][1] = vectors[i][1];
    }
    state.pc = jit_->GetPC();
    state.sp = jit_->GetSP();
    state.pstate = jit_->GetPstate();
    state.fpcr = jit_->GetFpcr();
    state.fpsr = jit_->GetFpsr();
    state.tpidrEl0 = tpidrEl0_;
    state.tpidrroEl0 = tpidrroEl0_;
    return true;
}

bool DynarmicA64Adapter::invalidateCode(uint64_t address, size_t size) {
    if (!jit_ || size == 0 ||
        address > std::numeric_limits<uint64_t>::max() - size) {
        return false;
    }
    jit_->InvalidateCacheRange(address, size);
    return true;
}

ExitRecord DynarmicA64Adapter::runSlice(uint64_t guestTickBudget) {
    if (!jit_ || running_ || !budget_.begin(guestTickBudget)) {
        ExitRecord rejected{};
        rejected.kind = ExitKind::InvalidRequest;
        return rejected;
    }
    exit_ = {};
    running_ = true;
    const auto haltReason = jit_->Run();
    running_ = false;
    if (exit_.kind == ExitKind::None) {
        if (Dynarmic::Has(haltReason, Dynarmic::HaltReason::UserDefined1)) {
            setExit(ExitKind::ExplicitStop, jit_->GetPC());
        } else {
            // A JIT return without a callback or recognized stop is not a
            // successful guest boundary. Surface it as a backend fault.
            setExit(ExitKind::UnexpectedHalt, jit_->GetPC());
        }
    }
    const uint64_t consumedTicks = budget_.consumed();
    counterBase_ = consumedTicks > std::numeric_limits<uint64_t>::max() - counterBase_
        ? std::numeric_limits<uint64_t>::max()
        : counterBase_ + consumedTicks;
    budget_.end();
    return exit_;
}

void DynarmicA64Adapter::clearExclusiveState() {
    if (jit_ && !running_) {
        jit_->ClearExclusiveState();
        if (globalMonitor_) globalMonitor_->ClearProcessor(processorId_);
    }
}

void DynarmicA64Adapter::requestStop() {
    if (!jit_) return;
    setExit(ExitKind::ExplicitStop, jit_->GetPC());
    stopForExit();
}

std::optional<uint32_t> DynarmicA64Adapter::MemoryReadCode(uint64_t address) {
    uint32_t instruction = 0;
    if (!memory_.fetchCode(address, instruction)) {
        setExit(ExitKind::MemoryFault, jit_ ? jit_->GetPC() : address, 0, address);
        return std::nullopt;
    }
    return instruction;
}

uint8_t DynarmicA64Adapter::MemoryRead8(uint64_t address) {
    uint8_t value = 0;
    if (!memory_.read(address, &value, sizeof(value))) {
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
    }
    return value;
}

uint16_t DynarmicA64Adapter::MemoryRead16(uint64_t address) {
    std::array<uint8_t, 2> bytes{};
    if (!memory_.read(address, bytes.data(), bytes.size())) {
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
        return 0;
    }
    return decodeLittleEndian<uint16_t>(bytes.data());
}

uint32_t DynarmicA64Adapter::MemoryRead32(uint64_t address) {
    std::array<uint8_t, 4> bytes{};
    if (!memory_.read(address, bytes.data(), bytes.size())) {
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
        return 0;
    }
    return decodeLittleEndian<uint32_t>(bytes.data());
}

uint64_t DynarmicA64Adapter::MemoryRead64(uint64_t address) {
    std::array<uint8_t, 8> bytes{};
    if (!memory_.read(address, bytes.data(), bytes.size())) {
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
        return 0;
    }
    return decodeLittleEndian<uint64_t>(bytes.data());
}

Dynarmic::A64::Vector DynarmicA64Adapter::MemoryRead128(uint64_t address) {
    std::array<uint8_t, 16> bytes{};
    if (!memory_.read(address, bytes.data(), bytes.size())) {
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
        return {};
    }
    return {decodeLittleEndian<uint64_t>(bytes.data()),
            decodeLittleEndian<uint64_t>(bytes.data() + 8)};
}

// Match Dynarmic's exclusive callback lock order: monitor -> guest address
// space. Clearing reservations and committing the store are one transaction;
// a concurrent LDAXR cannot establish a reservation in between them.
void DynarmicA64Adapter::MemoryWrite8(uint64_t address, uint8_t value) {
    if (!globalMonitor_->ClearAndPerformOperation(
            [&] { return memory_.write(address, &value, sizeof(value)); })) {
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
    }
}

void DynarmicA64Adapter::MemoryWrite16(uint64_t address, uint16_t value) {
    std::array<uint8_t, 2> bytes{};
    encodeLittleEndian(value, bytes.data());
    if (!globalMonitor_->ClearAndPerformOperation(
            [&] { return memory_.write(address, bytes.data(), bytes.size()); }))
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
}

void DynarmicA64Adapter::MemoryWrite32(uint64_t address, uint32_t value) {
    std::array<uint8_t, 4> bytes{};
    encodeLittleEndian(value, bytes.data());
    if (!globalMonitor_->ClearAndPerformOperation(
            [&] { return memory_.write(address, bytes.data(), bytes.size()); }))
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
}

void DynarmicA64Adapter::MemoryWrite64(uint64_t address, uint64_t value) {
    std::array<uint8_t, 8> bytes{};
    encodeLittleEndian(value, bytes.data());
    if (!globalMonitor_->ClearAndPerformOperation(
            [&] { return memory_.write(address, bytes.data(), bytes.size()); }))
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
}

void DynarmicA64Adapter::MemoryWrite128(uint64_t address,
                                        Dynarmic::A64::Vector value) {
    std::array<uint8_t, 16> bytes{};
    encodeLittleEndian(value[0], bytes.data());
    encodeLittleEndian(value[1], bytes.data() + 8);
    if (!globalMonitor_->ClearAndPerformOperation(
            [&] { return memory_.write(address, bytes.data(), bytes.size()); }))
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
}

bool DynarmicA64Adapter::MemoryWriteExclusive8(uint64_t address, uint8_t value,
                                                uint8_t expected) {
    const auto result = memory_.compareWrite(address, &expected, &value, sizeof(value));
    if (result == GuestCompareWriteResult::InvalidRange)
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
    return result == GuestCompareWriteResult::Exchanged;
}

bool DynarmicA64Adapter::MemoryWriteExclusive16(uint64_t address, uint16_t value,
                                                 uint16_t expected) {
    std::array<uint8_t, 2> desired{}, expectedBytes{};
    encodeLittleEndian(value, desired.data());
    encodeLittleEndian(expected, expectedBytes.data());
    const auto result = memory_.compareWrite(address, expectedBytes.data(),
                                             desired.data(), desired.size());
    if (result == GuestCompareWriteResult::InvalidRange)
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
    return result == GuestCompareWriteResult::Exchanged;
}

bool DynarmicA64Adapter::MemoryWriteExclusive32(uint64_t address, uint32_t value,
                                                 uint32_t expected) {
    std::array<uint8_t, 4> desired{}, expectedBytes{};
    encodeLittleEndian(value, desired.data());
    encodeLittleEndian(expected, expectedBytes.data());
    const auto result = memory_.compareWrite(address, expectedBytes.data(),
                                             desired.data(), desired.size());
    if (result == GuestCompareWriteResult::InvalidRange)
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
    return result == GuestCompareWriteResult::Exchanged;
}

bool DynarmicA64Adapter::MemoryWriteExclusive64(uint64_t address, uint64_t value,
                                                 uint64_t expected) {
    std::array<uint8_t, 8> desired{}, expectedBytes{};
    encodeLittleEndian(value, desired.data());
    encodeLittleEndian(expected, expectedBytes.data());
    const auto result = memory_.compareWrite(address, expectedBytes.data(),
                                             desired.data(), desired.size());
    if (result == GuestCompareWriteResult::InvalidRange)
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
    return result == GuestCompareWriteResult::Exchanged;
}

bool DynarmicA64Adapter::MemoryWriteExclusive128(uint64_t address,
                                                  Dynarmic::A64::Vector value,
                                                  Dynarmic::A64::Vector expected) {
    std::array<uint8_t, 16> desired{}, expectedBytes{};
    encodeLittleEndian(value[0], desired.data());
    encodeLittleEndian(value[1], desired.data() + 8);
    encodeLittleEndian(expected[0], expectedBytes.data());
    encodeLittleEndian(expected[1], expectedBytes.data() + 8);
    const auto result = memory_.compareWrite(address, expectedBytes.data(),
                                             desired.data(), desired.size());
    if (result == GuestCompareWriteResult::InvalidRange)
        setExit(ExitKind::MemoryFault, jit_->GetPC(), 0, address);
    return result == GuestCompareWriteResult::Exchanged;
}

void DynarmicA64Adapter::InterpreterFallback(uint64_t pc, size_t) {
    setExit(ExitKind::UnsupportedInstructionPath, pc);
}

void DynarmicA64Adapter::CallSVC(uint32_t swi) {
    setExit(ExitKind::SupervisorCall, jit_->GetPC(), swi);
}

void DynarmicA64Adapter::ExceptionRaised(uint64_t pc,
                                         Dynarmic::A64::Exception exception) {
    setExit(ExitKind::GuestException, pc, static_cast<uint32_t>(exception));
}

void DynarmicA64Adapter::InstructionSynchronizationBarrierRaised() {
    instructionSynchronizationBarrierCount_.fetch_add(1, std::memory_order_relaxed);
}

void DynarmicA64Adapter::AddTicks(uint64_t ticks) {
    if (!budget_.add(ticks) || budget_.remaining() == 0) {
        setExit(ExitKind::SliceBudgetExhausted, jit_->GetPC());
    }
}

uint64_t DynarmicA64Adapter::GetTicksRemaining() {
    return budget_.remaining();
}

uint64_t DynarmicA64Adapter::GetCNTPCT() {
    const uint64_t consumed = budget_.consumed();
    return consumed > std::numeric_limits<uint64_t>::max() - counterBase_
        ? std::numeric_limits<uint64_t>::max()
        : counterBase_ + consumed;
}

void DynarmicA64Adapter::setExit(ExitKind kind, uint64_t pc, uint32_t code,
                                 uint64_t address) {
    if (exit_.kind != ExitKind::None) return;
    exit_.kind = kind;
    exit_.guestPc = pc;
    if (kind == ExitKind::SupervisorCall) exit_.svcNumber = code;
    if (kind == ExitKind::GuestException) exit_.exceptionCode = code;
    if (kind == ExitKind::MemoryFault ||
        kind == ExitKind::UnsupportedExclusiveAccess) {
        exit_.faultAddress = address;
    }
    stopForExit();
}

void DynarmicA64Adapter::stopForExit() {
    if (jit_ && jit_->IsExecuting()) {
        jit_->HaltExecution(Dynarmic::HaltReason::UserDefined1);
    }
}

} // namespace peanuts::cpu
