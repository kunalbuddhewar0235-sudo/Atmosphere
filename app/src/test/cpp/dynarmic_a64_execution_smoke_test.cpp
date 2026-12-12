#include "dynarmic_a64_adapter.h"
#include "guest_thread_cfi.h"
#include "guest_thread_startup_frame.h"
#include "dynarmic/frontend/A64/a64_ir_emitter.h"
#include "dynarmic/ir/basic_block.h"
#include "dynarmic/ir/opcodes.h"
#include "guest_process_executor.h"
#include "guest_process_scheduler.h"
#include "cooperative_sync_domain.h"
#include "mapped_guest_address_space.h"
#include "static_elf64_aarch64_loader.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <cstring>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <mutex>
#include <thread>
#include <unordered_set>
#include <vector>

using namespace peanuts::cpu;

namespace {

template <size_t N>
void put32(std::array<uint8_t, N>& bytes, size_t offset, uint32_t value) {
    assert(offset <= bytes.size() - sizeof(value));
    bytes[offset] = static_cast<uint8_t>(value);
    bytes[offset + 1] = static_cast<uint8_t>(value >> 8u);
    bytes[offset + 2] = static_cast<uint8_t>(value >> 16u);
    bytes[offset + 3] = static_cast<uint8_t>(value >> 24u);
}

A64ThreadState initialState(uint64_t pc) {
    A64ThreadState state{};
    state.pc = pc;
    state.sp = 0x7000;
    state.pstate = 0xA0000000; // Dynarmic exposes the architectural NZCV subset.
    state.fpcr = 0x01000000;
    state.fpsr = 0x00000001;
    state.tpidrEl0 = 0x12345000;
    state.tpidrroEl0 = 0x98765000;
    state.q[31][0] = 0x1122334455667788ull;
    state.q[31][1] = 0x8877665544332211ull;
    return state;
}


class BlockingWriteAddressSpace final : public GuestAddressSpace {
public:
    bool map(uint64_t base, size_t size, GuestMemoryPermission permissions,
             const uint8_t* initialData = nullptr) {
        return backing_.map(base, size, permissions, initialData);
    }

    void blockNextWrite(uint64_t address) {
        std::lock_guard lock(mutex_);
        blocked_write_address_ = address;
        block_next_write_ = true;
        write_entered_ = false;
        release_write_ = false;
    }

    void watchRead(uint64_t address) {
        std::lock_guard lock(mutex_);
        watched_read_address_ = address;
        watch_read_ = true;
        watched_read_seen_ = false;
    }

    bool waitForBlockedWrite(std::chrono::milliseconds timeout) {
        std::unique_lock lock(mutex_);
        return changed_.wait_for(lock, timeout, [this] { return write_entered_; });
    }

    bool waitForWatchedRead(std::chrono::milliseconds timeout) {
        std::unique_lock lock(mutex_);
        return changed_.wait_for(lock, timeout, [this] { return watched_read_seen_; });
    }

    void releaseBlockedWrite() {
        std::lock_guard lock(mutex_);
        release_write_ = true;
        changed_.notify_all();
    }

    void failNextTlsReleaseAttempts(size_t count) {
        std::lock_guard lock(mutex_);
        tls_release_failures_remaining_ = count;
    }

    bool read(uint64_t address, uint8_t* destination, size_t size) override {
        {
            std::lock_guard lock(mutex_);
            if (watch_read_ && address == watched_read_address_) {
                watched_read_seen_ = true;
                changed_.notify_all();
            }
        }
        return backing_.read(address, destination, size);
    }

    bool write(uint64_t address, const uint8_t* source, size_t size) override {
        std::unique_lock lock(mutex_);
        if (block_next_write_ && address == blocked_write_address_) {
            block_next_write_ = false;
            write_entered_ = true;
            changed_.notify_all();
            // condition_variable::wait releases mutex_, allowing the second
            // adapter's read callback to report whether it entered too early.
            changed_.wait(lock, [this] { return release_write_; });
        }
        lock.unlock();
        return backing_.write(address, source, size);
    }

    GuestCompareWriteResult compareWrite(uint64_t address,
        const uint8_t* expected, const uint8_t* desired, size_t size) override {
        return backing_.compareWrite(address, expected, desired, size);
    }

    bool fetchCode(uint64_t address, uint32_t& instruction) override {
        return backing_.fetchCode(address, instruction);
    }

private:
    bool allocateThreadLocalRegion(uint64_t& outAddress) override {
        return backing_.allocateThreadLocalRegion(outAddress);
    }
    bool releaseThreadLocalRegion(uint64_t address) override {
        {
            std::lock_guard lock(mutex_);
            if (tls_release_failures_remaining_ != 0) {
                --tls_release_failures_remaining_;
                return false;
            }
        }
        return backing_.releaseThreadLocalRegion(address);
    }
    bool validateWrite(uint64_t address, size_t size) const override {
        return backing_.validateWrite(address, size);
    }

    MappedGuestAddressSpace backing_{8192};
    std::mutex mutex_;
    std::condition_variable changed_;
    uint64_t blocked_write_address_ = 0;
    uint64_t watched_read_address_ = 0;
    bool block_next_write_ = false;
    bool write_entered_ = false;
    bool release_write_ = false;
    bool watch_read_ = false;
    bool watched_read_seen_ = false;
    size_t tls_release_failures_remaining_ = 0;
};

void testArithmeticStoreAndStateRoundTrip() {
    MappedGuestAddressSpace memory(4096);
    std::array<uint8_t, 32> code{};
    // MOVZ X1, #0x1000; MOVZ X2, #42; STR X2, [X1];
    // ADD X0, X2, #1; SVC #0.
    put32(code, 0, 0xd2820001);
    put32(code, 4, 0xd2800542);
    put32(code, 8, 0xf9000022);
    put32(code, 12, 0x91000440);
    put32(code, 16, 0xd4000001);
    assert(memory.map(0x2000, 20, GuestMemoryPermission::Read |
                      GuestMemoryPermission::Execute, code.data()));
    assert(memory.map(0x1000, 8, GuestMemoryPermission::Read |
                      GuestMemoryPermission::Write));

    DynarmicA64Adapter cpu(memory);
    assert(cpu.valid());
    assert(cpu.runSlice(0).kind == ExitKind::InvalidRequest);
    auto state = initialState(0x2000);
    assert(cpu.restoreThread(state));
    const auto exit = cpu.runSlice(100);
    assert(exit.kind == ExitKind::SupervisorCall);
    assert(exit.svcNumber == 0);
    // Dynarmic reports the architectural PC after the SVC instruction.
    assert(exit.guestPc == 0x2014);

    A64ThreadState saved{};
    assert(cpu.saveThread(saved));
    assert(saved.x[0] == 43);
    assert(saved.x[1] == 0x1000);
    assert(saved.x[2] == 42);
    assert(saved.sp == 0x7000);
    assert(saved.pstate == 0xA0000000);
    assert(saved.fpcr == 0x01000000);
    assert(saved.fpsr == 0x00000001);
    assert(saved.tpidrEl0 == 0x12345000);
    assert(saved.tpidrroEl0 == 0x98765000);
    assert(saved.q[31][0] == 0x1122334455667788ull);
    assert(saved.q[31][1] == 0x8877665544332211ull);

    uint64_t stored = 0;
    uint8_t raw[8]{};
    assert(memory.read(0x1000, raw, sizeof(raw)));
    for (unsigned i = 0; i < 8; ++i) stored |= uint64_t{raw[i]} << (i * 8u);
    assert(stored == 42);

    // Value-owned architectural state can be restored into a fresh thread state.
    saved.pc = 0x2010;
    saved.x[0] = 99;
    assert(cpu.restoreThread(saved));
    A64ThreadState restored{};
    assert(cpu.saveThread(restored));
    assert(restored.x[0] == 99 && restored.pc == 0x2010);
}


void testA64ExclusiveLoadStoreAcrossGuestSlices() {
    // Two Dynarmic A64 processors share one pinned-version ExclusiveMonitor.
    // A scheduler budget yield is not an architectural exception: the local
    // reservation must survive it. A store from another core must invalidate it.
    Dynarmic::ExclusiveMonitor monitor(2);
    MappedGuestAddressSpace memory(4096);
    std::array<uint8_t, 16> code0{};
    std::array<uint8_t, 8> code1{};
    put32(code0, 0, 0xC85F7C20); // LDXR X0, [X1]
    put32(code0, 4, 0x14000001); // B +4: end the JIT block after LDXR
    put32(code0, 8, 0xC8027C23); // STXR W2, X3, [X1]
    put32(code0, 12, 0xD4000001); // SVC #0: report completion after STXR
    put32(code1, 0, 0xF9000024); // STR X4, [X1]
    put32(code1, 4, 0xD4000001);
    assert(memory.map(0x1000, code0.size(), GuestMemoryPermission::Read |
                      GuestMemoryPermission::Execute, code0.data()));
    assert(memory.map(0x2000, code1.size(), GuestMemoryPermission::Read |
                      GuestMemoryPermission::Execute, code1.data()));
    assert(memory.map(0x3000, 8, GuestMemoryPermission::Read |
                      GuestMemoryPermission::Write));
    uint64_t initial = 5;
    uint8_t raw[8]{};
    for (size_t i=0;i<8;++i) raw[i]=static_cast<uint8_t>(initial>>(i*8));
    assert(memory.write(0x3000,raw,sizeof(raw)));

    DynarmicA64Adapter core0(memory,&monitor,0);
    DynarmicA64Adapter core1(memory,&monitor,1);
    auto state0=initialState(0x1000);
    state0.x[1]=0x3000;
    state0.x[3]=7;
    assert(core0.restoreThread(state0));
    // The explicit branch terminates the translated block after LDXR.
    // Dynarmic accounts ticks at block exit, so budget exactly two instructions.
    auto exit=core0.runSlice(2);
    assert(exit.kind==ExitKind::SliceBudgetExhausted);
    A64ThreadState saved0{};
    assert(core0.saveThread(saved0));
    assert(saved0.x[0]==5 && saved0.pc==0x1008);

    // A regular store from another emulated core clears outstanding
    // reservations conservatively before mutating shared guest memory.
    auto state1=initialState(0x2000);
    state1.x[1]=0x3000;
    state1.x[4]=9;
    assert(core1.restoreThread(state1));
    exit=core1.runSlice(100);
    assert(exit.kind==ExitKind::SupervisorCall);
    assert(core1.saveThread(state1));
    assert(state1.pc==0x2008);

    assert(core0.restoreThread(saved0));
    exit=core0.runSlice(100);
    assert(exit.kind==ExitKind::SupervisorCall);
    assert(core0.saveThread(saved0));
    assert(saved0.x[2]!=0); // STXR failed after the intervening ordinary store.
    assert(memory.read(0x3000,raw,sizeof(raw)));
    uint64_t observed=0;for(size_t i=0;i<8;++i)observed|=uint64_t{raw[i]}<<(i*8);
    assert(observed==9);

    // A fresh LDXR/STXR pair succeeds when the scheduler yields only at its
    // instruction budget boundary, without injecting an SVC between them.
    saved0.pc=0x1000;
    saved0.x[3]=11;
    assert(core0.restoreThread(saved0));
    exit=core0.runSlice(2);
    assert(exit.kind==ExitKind::SliceBudgetExhausted);
    assert(core0.saveThread(saved0));
    assert(saved0.pc==0x1008);
    assert(core0.restoreThread(saved0));
    exit=core0.runSlice(100);
    assert(exit.kind==ExitKind::SupervisorCall);
    assert(core0.saveThread(saved0));
    assert(saved0.x[2]==0);
    assert(memory.read(0x3000,raw,sizeof(raw)));
    observed=0;for(size_t i=0;i<8;++i)observed|=uint64_t{raw[i]}<<(i*8);
    assert(observed==11);
}
void testA64ExclusiveClearSemantics() {
    // CLREX is an architectural operation: it clears the current processor's
    // reservation, so a following STXR must fail without changing memory.
    {
        MappedGuestAddressSpace memory(4096);
        std::array<uint8_t, 16> code{};
        put32(code, 0, 0xC85F7C20); // LDXR X0, [X1]
        put32(code, 4, 0xD5033F5F); // CLREX
        put32(code, 8, 0xC8027C23); // STXR W2, X3, [X1]
        put32(code, 12, 0xD4000001); // SVC #0
        assert(memory.map(0x4000, code.size(), GuestMemoryPermission::Read |
                          GuestMemoryPermission::Execute, code.data()));
        assert(memory.map(0x5000, 8, GuestMemoryPermission::Read |
                          GuestMemoryPermission::Write));
        const uint64_t initial = 0x1122334455667788ull;
        uint8_t bytes[8]{};
        for (size_t i = 0; i < sizeof(bytes); ++i)
            bytes[i] = static_cast<uint8_t>(initial >> (i * 8));
        assert(memory.write(0x5000, bytes, sizeof(bytes)));

        DynarmicA64Adapter cpu(memory);
        auto state = initialState(0x4000);
        state.x[1] = 0x5000;
        state.x[3] = 0xAABBCCDDEEFF0011ull;
        assert(cpu.restoreThread(state));
        const auto exit = cpu.runSlice(100);
        assert(exit.kind == ExitKind::SupervisorCall);
        A64ThreadState saved{};
        assert(cpu.saveThread(saved));
        assert(saved.x[2] != 0); // CLREX made the exclusive store fail.
        assert(memory.read(0x5000, bytes, sizeof(bytes)));
        uint64_t observed = 0;
        for (size_t i = 0; i < sizeof(bytes); ++i)
            observed |= uint64_t{bytes[i]} << (i * 8);
        assert(observed == initial);
    }

    // A cooperative scheduler yield preserves the reservation, but the
    // executor's explicit per-thread cleanup hook must invalidate it.
    {
        MappedGuestAddressSpace memory(4096);
        std::array<uint8_t, 16> code{};
        put32(code, 0, 0xC85F7C20); // LDXR X0, [X1]
        put32(code, 4, 0x14000001); // B +4: stop block after LDXR
        put32(code, 8, 0xC8027C23); // STXR W2, X3, [X1]
        put32(code, 12, 0xD4000001); // SVC #0
        assert(memory.map(0x6000, code.size(), GuestMemoryPermission::Read |
                          GuestMemoryPermission::Execute, code.data()));
        assert(memory.map(0x7000, 8, GuestMemoryPermission::Read |
                          GuestMemoryPermission::Write));
        const uint64_t initial = 0x8877665544332211ull;
        uint8_t bytes[8]{};
        for (size_t i = 0; i < sizeof(bytes); ++i)
            bytes[i] = static_cast<uint8_t>(initial >> (i * 8));
        assert(memory.write(0x7000, bytes, sizeof(bytes)));

        DynarmicA64Adapter cpu(memory);
        auto state = initialState(0x6000);
        state.x[1] = 0x7000;
        state.x[3] = 0x0102030405060708ull;
        assert(cpu.restoreThread(state));
        assert(cpu.runSlice(2).kind == ExitKind::SliceBudgetExhausted);
        A64ThreadState saved{};
        assert(cpu.saveThread(saved));
        assert(saved.pc == 0x6008 && saved.x[0] == initial);

        cpu.clearExclusiveState();
        assert(cpu.restoreThread(saved));
        const auto exit = cpu.runSlice(100);
        assert(exit.kind == ExitKind::SupervisorCall);
        assert(cpu.saveThread(saved));
        assert(saved.x[2] != 0); // Explicit reservation cleanup invalidated STXR.
        assert(memory.read(0x7000, bytes, sizeof(bytes)));
        uint64_t observed = 0;
        for (size_t i = 0; i < sizeof(bytes); ++i)
            observed |= uint64_t{bytes[i]} << (i * 8);
        assert(observed == initial);
    }
}


void testA64ExclusiveStoreTransactionBlocksConcurrentExclusiveLoad() {
    constexpr uint64_t writerCodeAddress = 0x1000;
    constexpr uint64_t readerCodeAddress = 0x2000;
    constexpr uint64_t sharedDataAddress = 0x3000;
    const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
    const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;

    BlockingWriteAddressSpace memory;
    std::array<uint8_t, 8> writerCode{};
    std::array<uint8_t, 16> readerCode{};
    put32(writerCode, 0, 0xF9000024); // STR X4, [X1]
    put32(writerCode, 4, 0xD4000001); // SVC #0
    put32(readerCode, 0, 0xC85F7C20); // LDXR X0, [X1]
    put32(readerCode, 4, 0x14000001); // B +4: end the block after LDXR
    put32(readerCode, 8, 0xC8027C23); // STXR W2, X3, [X1]
    put32(readerCode, 12, 0xD4000001); // SVC #0
    assert(memory.map(writerCodeAddress, writerCode.size(), rx, writerCode.data()));
    assert(memory.map(readerCodeAddress, readerCode.size(), rx, readerCode.data()));

    uint64_t initialValue = 5;
    std::array<uint8_t, sizeof(initialValue)> initialBytes{};
    for (size_t i = 0; i < initialBytes.size(); ++i)
        initialBytes[i] = static_cast<uint8_t>(initialValue >> (i * 8));
    assert(memory.map(sharedDataAddress, initialBytes.size(), rw, initialBytes.data()));

    Dynarmic::ExclusiveMonitor monitor(2);
    DynarmicA64Adapter writer(memory, &monitor, 0);
    DynarmicA64Adapter reader(memory, &monitor, 1);
    auto writerState = initialState(writerCodeAddress);
    writerState.x[1] = sharedDataAddress;
    writerState.x[4] = 7; // Change the value while the second adapter is waiting.
    auto readerState = initialState(readerCodeAddress);
    readerState.x[1] = sharedDataAddress;
    readerState.x[3] = 9;
    assert(writer.restoreThread(writerState));
    assert(reader.restoreThread(readerState));

    memory.watchRead(sharedDataAddress);
    memory.blockNextWrite(sharedDataAddress);

    ExitRecord writerExit{};
    ExitRecord readerExit{};
    std::thread writerThread([&] { writerExit = writer.runSlice(100); });
    assert(memory.waitForBlockedWrite(std::chrono::seconds(2)));

    std::atomic<bool> readerStarted{false};
    std::thread readerThread([&] {
        readerStarted.store(true, std::memory_order_release);
        readerExit = reader.runSlice(2);
    });
    while (!readerStarted.load(std::memory_order_acquire))
        std::this_thread::yield();

    // With the broken split Clear(); write() sequence, LDAXR reaches the
    // memory callback while the writer is paused and observes the old value.
    // The fixed monitor transaction keeps the monitor locked until the write
    // commits, so this read callback must not run early.
    const bool readBeforeStoreCommit =
        memory.waitForWatchedRead(std::chrono::milliseconds(200));
    memory.releaseBlockedWrite();
    writerThread.join();
    readerThread.join();

    assert(!readBeforeStoreCommit);
    assert(writerExit.kind == ExitKind::SupervisorCall);
    assert(readerExit.kind == ExitKind::SliceBudgetExhausted);
    assert(memory.waitForWatchedRead(std::chrono::seconds(1)));

    A64ThreadState savedReader{};
    assert(reader.saveThread(savedReader));
    assert(savedReader.pc == readerCodeAddress + 8);
    assert(savedReader.x[0] == 7); // LDXR linearized after the ordinary store.

    assert(reader.restoreThread(savedReader));
    const auto storeExclusiveExit = reader.runSlice(100);
    assert(storeExclusiveExit.kind == ExitKind::SupervisorCall);
    assert(reader.saveThread(savedReader));
    assert(savedReader.x[2] == 0); // STXR succeeds against the value it loaded.

    std::array<uint8_t, sizeof(uint64_t)> finalBytes{};
    assert(memory.read(sharedDataAddress, finalBytes.data(), finalBytes.size()));
    uint64_t finalValue = 0;
    for (size_t i = 0; i < finalBytes.size(); ++i)
        finalValue |= uint64_t{finalBytes[i]} << (i * 8);
    assert(finalValue == 9);
}


void testA64TwoProcessorExclusiveReservationCompetition() {
    constexpr uint64_t core0Code = 0x1000;
    constexpr uint64_t core1Code = 0x2000;
    constexpr uint64_t dataBase = 0x3000;
    constexpr size_t dataSize = 128;
    const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
    const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
    MappedGuestAddressSpace memory(4096);
    std::array<uint8_t, 16> code0{}, code1{};
    for (auto* code : {&code0, &code1}) {
        put32(*code, 0, 0xC85F7C20);
        put32(*code, 4, 0x14000001);
        put32(*code, 8, 0xC8027C23);
        put32(*code, 12, 0xD4000001);
    }
    assert(memory.map(core0Code, code0.size(), rx, code0.data()));
    assert(memory.map(core1Code, code1.size(), rx, code1.data()));
    std::array<uint8_t, dataSize> initial{};
    initial[0] = 5;
    initial[8] = 6;
    initial[64] = 7;
    assert(memory.map(dataBase, initial.size(), rw, initial.data()));
    Dynarmic::ExclusiveMonitor monitor(2);
    DynarmicA64Adapter core0(memory, &monitor, 0);
    DynarmicA64Adapter core1(memory, &monitor, 1);
    const auto read64 = [](const std::array<uint8_t, dataSize>& bytes, size_t offset) {
        uint64_t value = 0;
        for (size_t i = 0; i < 8; ++i)
            value |= uint64_t{bytes[offset + i]} << (i * 8);
        return value;
    };
    const auto valueAt = [&](const std::array<uint8_t, dataSize>& bytes, uint64_t address) {
        assert(address >= dataBase && address - dataBase <= dataSize - sizeof(uint64_t));
        return read64(bytes, static_cast<size_t>(address - dataBase));
    };
    const auto executePair = [&](uint64_t address0, uint64_t address1,
                                 uint64_t desired0, uint64_t desired1,
                                 bool expectSecondSuccess) {
        assert(memory.write(dataBase, initial.data(), initial.size()));
        auto state0 = initialState(core0Code);
        state0.x[1] = address0;
        state0.x[3] = desired0;
        auto state1 = initialState(core1Code);
        state1.x[1] = address1;
        state1.x[3] = desired1;
        assert(core0.restoreThread(state0) && core1.restoreThread(state1));
        assert(core0.runSlice(2).kind == ExitKind::SliceBudgetExhausted);
        assert(core1.runSlice(2).kind == ExitKind::SliceBudgetExhausted);
        A64ThreadState saved0{}, saved1{};
        assert(core0.saveThread(saved0) && saved0.pc == core0Code + 8);
        assert(core1.saveThread(saved1) && saved1.pc == core1Code + 8);
        assert(core0.restoreThread(saved0));
        assert(core0.runSlice(100).kind == ExitKind::SupervisorCall);
        assert(core0.saveThread(saved0) && saved0.x[2] == 0);
        assert(core1.restoreThread(saved1));
        assert(core1.runSlice(100).kind == ExitKind::SupervisorCall);
        assert(core1.saveThread(saved1));
        assert((saved1.x[2] == 0) == expectSecondSuccess);
        std::array<uint8_t, dataSize> observed{};
        assert(memory.read(dataBase, observed.data(), observed.size()));
        assert(valueAt(observed, address0) == desired0);
        const uint64_t expectedSecond = expectSecondSuccess
            ? desired1
            : (address0 == address1 ? desired0 : valueAt(initial, address1));
        assert(valueAt(observed, address1) == expectedSecond);
    };
    executePair(dataBase, dataBase, 11, 22, false);
    executePair(dataBase, dataBase + 8, 33, 44, false);
    executePair(dataBase, dataBase + 64, 55, 66, true);
}
void testA64UnrelatedOrdinaryStoreConservativelyInvalidatesReservations() {
    constexpr uint64_t exclusiveCode = 0x4000;
    constexpr uint64_t storeCode = 0x5000;
    constexpr uint64_t dataA = 0x6000;
    constexpr uint64_t dataB = 0x6008;
    const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
    const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;

    MappedGuestAddressSpace memory(4096);
    std::array<uint8_t, 16> exclusive{}, ordinary{};
    put32(exclusive, 0, 0xC85F7C20);  // LDXR X0, [X1]
    put32(exclusive, 4, 0x14000001);  // B +4
    put32(exclusive, 8, 0xC8027C23);  // STXR W2, X3, [X1]
    put32(exclusive, 12, 0xD4000001);
    put32(ordinary, 0, 0xF9000024); // STR X4, [X1]
    put32(ordinary, 4, 0xD4000001);
    assert(memory.map(exclusiveCode, exclusive.size(), rx, exclusive.data()));
    assert(memory.map(storeCode, 8, rx, ordinary.data()));
    std::array<uint8_t, 16> initial{};
    initial[0] = 5;
    initial[8] = 6;
    assert(memory.map(dataA, initial.size(), rw, initial.data()));

    Dynarmic::ExclusiveMonitor monitor(2);
    DynarmicA64Adapter exclusiveCore(memory, &monitor, 0);
    DynarmicA64Adapter ordinaryCore(memory, &monitor, 1);
    auto exclusiveState = initialState(exclusiveCode);
    exclusiveState.x[1] = dataA;
    exclusiveState.x[3] = 77;
    auto ordinaryState = initialState(storeCode);
    ordinaryState.x[1] = dataB;
    ordinaryState.x[4] = 99;

    assert(exclusiveCore.restoreThread(exclusiveState));
    assert(exclusiveCore.runSlice(2).kind == ExitKind::SliceBudgetExhausted);
    A64ThreadState saved{};
    assert(exclusiveCore.saveThread(saved) && saved.x[0] == 5);

    assert(ordinaryCore.restoreThread(ordinaryState));
    assert(ordinaryCore.runSlice(100).kind == ExitKind::SupervisorCall);

    assert(exclusiveCore.restoreThread(saved));
    assert(exclusiveCore.runSlice(100).kind == ExitKind::SupervisorCall);
    assert(exclusiveCore.saveThread(saved) && saved.x[2] != 0);

    std::array<uint8_t, 16> observed{};
    assert(memory.read(dataA, observed.data(), observed.size()));
    assert(observed[0] == 5);
    assert(observed[8] == 99);
    // Conservative contract: any ordinary store clears all pinned monitor entries.
}

void testGuestProcessorSlotReuseClearsExclusiveState() {
    using peanuts::runtime::GuestProcessExecutor;
    using Session = peanuts::runtime::GuestProcessSession;
    const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
    const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;

    auto memory = std::make_unique<MappedGuestAddressSpace>(8192);
    std::array<uint8_t, 8> firstCode{}, reusedSlotCode{};
    put32(firstCode, 0, 0xC85F7C20); // LDXR X0, [X1]
    put32(firstCode, 4, 0x14000001); // B +4
    put32(reusedSlotCode, 0, 0xC8027C23); // STXR without a prior LDXR
    put32(reusedSlotCode, 4, 0xD4000001);
    assert(memory->map(0x7000, firstCode.size(), rx, firstCode.data()));
    assert(memory->map(0x8000, reusedSlotCode.size(), rx, reusedSlotCode.data()));
    const uint64_t initial = 0x1122334455667788ull;
    std::array<uint8_t, 8> initialBytes{};
    for (size_t i = 0; i < initialBytes.size(); ++i)
        initialBytes[i] = static_cast<uint8_t>(initial >> (i * 8));
    assert(memory->map(0x9000, initialBytes.size(), rw, initialBytes.data()));

    GuestProcessExecutor process;
    assert(process.create(std::move(memory)));
    assert(process.beginLoading() && process.finishLoading());
    auto firstState = initialState(0x7000);
    firstState.x[1] = 0x9000;
    firstState.x[3] = 1;
    assert(process.addThread(1, firstState));
    assert(process.activeProcessorSlotCount() == 1);
    assert(process.runSlice(1, 2).kind == ExitKind::SliceBudgetExhausted);
    assert(process.terminateThread(1));
    assert(process.activeAdapterCount() == 0);
    assert(process.activeProcessorSlotCount() == 0);

    auto secondState = initialState(0x8000);
    secondState.x[1] = 0x9000;
    secondState.x[3] = 0xAABBCCDDEEFF0011ull;
    assert(process.addThread(2, secondState)); // released processor ID is reused
    assert(process.activeProcessorSlotCount() == 1);
    assert(process.runSlice(2, 100).kind == ExitKind::SupervisorCall);

    Session::ThreadRecord saved{};
    assert(process.thread(2, saved));
    assert(saved.context.x[2] != 0); // no inherited reservation in the reused JIT slot
    std::array<uint8_t, 8> observed{};
    assert(process.addressSpaceUnsafe()->read(0x9000, observed.data(), observed.size()));
    assert(observed == initialBytes);

    assert(process.requestStop());
    assert(process.state() == Session::State::Stopped);
    process.reset();
}

void testCodeCacheInvalidation() {
    MappedGuestAddressSpace memory(4096);
    std::array<uint8_t, 32> code{};
    put32(code, 0, 0xd2800020); // MOVZ X0, #1
    put32(code, 4, 0xd4000001); // SVC #0
    assert(memory.map(0x3000, 8, GuestMemoryPermission::Read |
                      GuestMemoryPermission::Write |
                      GuestMemoryPermission::Execute, code.data()));

    DynarmicA64Adapter cpu(memory);
    auto state = initialState(0x3000);
    assert(cpu.restoreThread(state));
    assert(cpu.runSlice(100).kind == ExitKind::SupervisorCall);
    A64ThreadState saved{};
    assert(cpu.saveThread(saved));
    assert(saved.x[0] == 1);

    const uint8_t replacement[4] = {0x40, 0x00, 0x80, 0xd2}; // MOVZ X0, #2
    assert(memory.write(0x3000, replacement, sizeof(replacement)));
    assert(cpu.invalidateCode(0x3000, sizeof(replacement)));
    saved.pc = 0x3000;
    saved.x[0] = 0;
    assert(cpu.restoreThread(saved));
    assert(cpu.runSlice(100).kind == ExitKind::SupervisorCall);
    assert(cpu.saveThread(saved));
    assert(saved.x[0] == 2);
    assert(!cpu.invalidateCode(0x3000, 0));
}

void testExecuteAndDataPermissionFaults() {
    {
        MappedGuestAddressSpace memory(4096);
        const uint8_t instruction[4] = {0x20, 0x00, 0x80, 0xd2};
        assert(memory.map(0x4000, sizeof(instruction),
                          GuestMemoryPermission::Read |
                          GuestMemoryPermission::Write, instruction));
        DynarmicA64Adapter cpu(memory);
        assert(cpu.restoreThread(initialState(0x4000)));
        const auto exit = cpu.runSlice(10);
        assert(exit.kind == ExitKind::MemoryFault);
        assert(exit.faultAddress == 0x4000);
    }
    {
        MappedGuestAddressSpace memory(4096);
        std::array<uint8_t, 8> code{};
        put32(code, 0, 0xf9400020); // LDR X0, [X1]
        put32(code, 4, 0xd4000001); // SVC #0
        assert(memory.map(0x5000, 8, GuestMemoryPermission::Read |
                          GuestMemoryPermission::Execute, code.data()));
        DynarmicA64Adapter cpu(memory);
        auto state = initialState(0x5000);
        state.x[1] = 0x9000; // intentionally unmapped
        assert(cpu.restoreThread(state));
        const auto exit = cpu.runSlice(10);
        assert(exit.kind == ExitKind::MemoryFault);
        assert(exit.faultAddress == 0x9000);
    }
    {
        MappedGuestAddressSpace memory(4096);
        std::array<uint8_t, 8> code{};
        put32(code, 0, 0xf9000020); // STR X0, [X1]
        put32(code, 4, 0xd4000001);
        assert(memory.map(0x6000, 8, GuestMemoryPermission::Read |
                          GuestMemoryPermission::Execute, code.data()));
        DynarmicA64Adapter cpu(memory);
        auto state = initialState(0x6000);
        state.x[0] = 7;
        state.x[1] = 0xa000; // intentionally unmapped
        assert(cpu.restoreThread(state));
        const auto exit = cpu.runSlice(10);
        assert(exit.kind == ExitKind::MemoryFault);
        assert(exit.faultAddress == 0xa000);
    }
}


void testExecutorProcessOwnershipAndChildExitIsolation() {
    using peanuts::runtime::GuestProcessExecutor;
    using peanuts::runtime::GuestProcessSyncRuntime;
    using peanuts::runtime::GuestProcessSyncObject;
    using peanuts::runtime::GuestProcessHandleTable;
    using peanuts::runtime::GuestThreadSyncObject;
    using Session = peanuts::runtime::GuestProcessSession;

    GuestProcessExecutor process;
    assert(process.create(std::make_unique<MappedGuestAddressSpace>(8192)));
    const uint64_t pid = process.processId();
    assert(pid != 0);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.processCount(); }) == 1);
    GuestProcessSyncObject::State processState{};
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.processStateForId(pid, processState); }));
    assert(processState == GuestProcessSyncObject::State::Created);

    assert(process.beginLoading());
    assert(process.finishLoading());
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.processStateForId(pid, processState); }));
    assert(processState == GuestProcessSyncObject::State::Running);

    assert(process.addThread(101, initialState(0x5000)));
    assert(process.addThread(102, initialState(0x6000)));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.processThreadCount(pid); }) == 2);
    uint64_t ownerPid = 0;
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.processIdForThread(101, ownerPid); }));
    assert(ownerPid == pid);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.processIdForThread(102, ownerPid); }));
    assert(ownerPid == pid);

    GuestProcessSyncRuntime::Handle childA = 0, childB = 0, outsideObserver = 0;
    assert(process.guestThreadHandle(101, childA));
    assert(process.guestThreadHandle(102, childB));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.registerThread(999, outsideObserver); }));

    // Child A waits on child B. An unowned observer waits on child A.
    // Whole-process teardown must discard A's wait before signaling B, while
    // preserving the independent observer's single completion.
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.waitSynchronization(
        101, {childB}, 0x1100, -1); }).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.waitSynchronization(
        999, {childA}, 0x1104, -1); }).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.pendingWaitCount(); }) == 2);

    assert(process.requestStop());
    assert(process.state() == Session::State::Stopped);
    assert(process.processId() == 0);
    assert(process.liveThreadCount() == 0);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.processCount(); }) == 0);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.processThreadCount(pid); }) == 0);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.pendingWaitCount(); }) == 0);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.queuedCompletionCount(); }) == 1);
    auto observerCompletion = process.withSyncRuntime([&](auto& runtime) { return runtime.peekCompletion(); });
    assert(observerCompletion && observerCompletion->threadId == 999);
    assert(observerCompletion->resultCode ==
           static_cast<uint32_t>(GuestSyncSvcAbi::Result::Success));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.acknowledgeCompletion(observerCompletion->sequence); }));

    // No completion remains for the dead child A, and both child thread
    // objects remain signaled/waitable through their independently-held handles.
    assert(!process.withSyncRuntime([&](auto& runtime) { return runtime.canTerminateThread(101); }));
    assert(!process.withSyncRuntime([&](auto& runtime) { return runtime.canTerminateThread(102); }));
    for (const auto handle : {childA, childB}) {
        std::shared_ptr<GuestThreadSyncObject> object;
        assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleTable().getThread(handle, object); }) ==
               GuestProcessHandleTable::Result::Success);
        assert(object->isSignaled());
    }
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.canTerminateThread(999); }));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.terminateThread(999); }));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(childA); }));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(childB); }));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(outsideObserver); }));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) == 0);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.queuedCompletionCount(); }) == 0);

    GuestProcessSyncRuntime::Handle staleProcessHandle = 0xFFFFFFFFu;
    assert(!process.withSyncRuntime([&](auto& runtime) { return runtime.openProcessHandle(pid, staleProcessHandle); }));
    assert(staleProcessHandle == 0);
    process.reset();
    assert(process.state() == Session::State::Empty);
    assert(process.processId() == 0);
}

void testProcessAddressSpaceOwnershipAndTerminalIsolation() {
    using peanuts::runtime::GuestProcessExecutor;
    using Session = peanuts::runtime::GuestProcessSession;
    constexpr uint64_t sharedGuestVa = 0x18000;
    const auto permissions = GuestMemoryPermission::Read |
                             GuestMemoryPermission::Write;

    auto memoryA = std::make_unique<MappedGuestAddressSpace>(64 * 1024);
    auto memoryB = std::make_unique<MappedGuestAddressSpace>(64 * 1024);
    assert(memoryA->map(sharedGuestVa, 4096, permissions));
    assert(memoryB->map(sharedGuestVa, 4096, permissions));
    const uint8_t valueA = 0xA5;
    const uint8_t valueB = 0x5A;
    assert(memoryA->write(sharedGuestVa, &valueA, sizeof(valueA)));
    assert(memoryB->write(sharedGuestVa, &valueB, sizeof(valueB)));
    std::array<uint8_t, 4> stopCode{};
    put32(stopCode, 0, 0xd4000001); // SVC #0: controlled execution boundary.
    assert(memoryA->map(0x19000, stopCode.size(),
        GuestMemoryPermission::Read | GuestMemoryPermission::Execute,
        stopCode.data()));

    GuestProcessExecutor processA;
    GuestProcessExecutor processB;
    assert(processA.create(std::move(memoryA)));
    assert(processB.create(std::move(memoryB)));
    const uint64_t pidA = processA.processId();
    const uint64_t pidB = processB.processId();
    // Default executors share the application process manager, so their
    // process identities are distinct even though their address spaces are private.
    assert(pidA != 0 && pidB != 0 && pidA != pidB);
    assert(processA.addressSpaceOwnerProcessId() == pidA);
    assert(processB.addressSpaceOwnerProcessId() == pidB);
    assert(processA.addressSpaceUnsafe() != processB.addressSpaceUnsafe());

    // The session's owner binding is immutable and release is PID-scoped.
    const uint64_t wrongPid = pidA + 1;
    Session standalone;
    assert(standalone.create(std::make_unique<MappedGuestAddressSpace>(4096)));
    assert(standalone.bindAddressSpaceOwner(pidA));
    assert(!standalone.bindAddressSpaceOwner(wrongPid));
    assert(!standalone.ownsAddressSpace(wrongPid));
    assert(!standalone.releaseAddressSpace(wrongPid));
    assert(standalone.ownsAddressSpace(pidA));
    assert(standalone.beginLoading() && standalone.finishLoading());
    peanuts::cpu::A64ThreadState inertContext{};
    assert(standalone.addThread(1, inertContext));
    assert(standalone.addThread(2, inertContext));
    assert(standalone.startThread(1));
    assert(standalone.blockThread(1));
    assert(standalone.startThread(2));
    peanuts::cpu::ExitRecord terminalFault{};
    terminalFault.kind = ExitKind::MemoryFault;
    assert(standalone.saveThreadExit(2, inertContext, terminalFault));
    assert(standalone.state() == Session::State::Faulted);
    // A blocked thread record cannot pin a terminal process address space.
    assert(standalone.releaseAddressSpace(pidA));
    assert(!standalone.hasAddressSpace());
    assert(standalone.addressSpaceOwnerProcessId() == pidA);
    standalone.reset();
    assert(processA.hasAddressSpace() && processB.hasAddressSpace());

    assert(processA.beginLoading() && processA.finishLoading());
    assert(processB.beginLoading() && processB.finishLoading());
    assert(processA.addThread(1, initialState(0x19000)));
    const auto slice = processA.runSlice(1, 100);
    assert(slice.kind == ExitKind::SupervisorCall && slice.svcNumber == 0);
    assert(processA.activeAdapterCount() == 1);
    uint8_t observedA = 0, observedB = 0;
    assert(processA.addressSpaceUnsafe()->read(sharedGuestVa, &observedA, 1));
    assert(processB.addressSpaceUnsafe()->read(sharedGuestVa, &observedB, 1));
    assert(observedA == valueA && observedB == valueB);

    // Stop A. Its JITs/TLS and whole address space must be retired, without
    // affecting B's mapping at the identical guest virtual address.
    assert(processA.requestStop());
    assert(processA.state() == Session::State::Stopped);
    assert(processA.activeAdapterCount() == 0);
    assert(processA.threadLocalRegionCount() == 0);
    assert(!processA.hasAddressSpace());
    assert(processA.addressSpaceUnsafe() == nullptr);
    assert(processA.addressSpaceOwnerProcessId() == pidA);
    assert(processB.hasAddressSpace());
    observedB = 0;
    assert(processB.addressSpaceUnsafe()->read(sharedGuestVa, &observedB, 1));
    assert(observedB == valueB);
    assert(processB.requestStop());
    assert(!processB.hasAddressSpace());
}

void testSharedProcessManagerIdentityAndIsolation() {
    using peanuts::runtime::GuestProcessExecutor;
    using peanuts::runtime::GuestProcessManager;
    using peanuts::runtime::GuestProcessSyncRuntime;
    using peanuts::runtime::GuestSyncObject;
    using peanuts::runtime::GuestProcessHandleTable;

    constexpr uint64_t sharedVa = 0x24000;
    const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
    auto manager = std::make_shared<GuestProcessManager>();

    auto makeMemory = [&](uint8_t value) {
        auto memory = std::make_unique<MappedGuestAddressSpace>(64 * 1024);
        assert(memory->map(sharedVa, 4096, rw));
        assert(memory->write(sharedVa, &value, sizeof(value)));
        return memory;
    };

    GuestProcessExecutor processA(manager);
    GuestProcessExecutor processB(manager);
    assert(processA.create(makeMemory(0xA5)));
    assert(processB.create(makeMemory(0x5A)));

    const uint64_t pidA = processA.processId();
    const uint64_t pidB = processB.processId();
    assert(pidA != 0 && pidB != 0 && pidA != pidB);
    assert(processA.addressSpaceOwnerProcessId() == pidA);
    assert(processB.addressSpaceOwnerProcessId() == pidB);
    assert(manager->processCount() == 2);

    GuestProcessManager::State stateA{};
    GuestProcessManager::State stateB{};
    assert(manager->processState(pidA, stateA));
    assert(manager->processState(pidB, stateB));
    assert(stateA == GuestProcessManager::State::Created);
    assert(stateB == GuestProcessManager::State::Created);

    // The manager is shared, but per-process sync objects and handles are not.
    assert(&processA.processManager() == &processB.processManager());
    // Per-executor sync-runtime isolation is verified through distinct objects/handles below.
    GuestProcessSyncRuntime::Handle eventA = 0;
    GuestProcessSyncRuntime::Handle eventB = 0;
    assert(processA.withSyncRuntime([&](auto& runtime) { return runtime.createEvent(eventA); }));
    assert(processB.withSyncRuntime([&](auto& runtime) { return runtime.createEvent(eventB); }));
    std::shared_ptr<GuestSyncObject> objectA;
    std::shared_ptr<GuestSyncObject> objectB;
    assert(processA.withSyncRuntime([&](auto& runtime) { return runtime.handleTable().get(eventA, objectA); }) ==
           GuestProcessHandleTable::Result::Success);
    assert(processB.withSyncRuntime([&](auto& runtime) { return runtime.handleTable().get(eventB, objectB); }) ==
           GuestProcessHandleTable::Result::Success);
    assert(objectA && objectB && objectA != objectB);

    assert(processA.beginLoading() && processA.finishLoading());
    assert(processB.beginLoading() && processB.finishLoading());
    assert(manager->processState(pidA, stateA));
    assert(manager->processState(pidB, stateB));
    assert(stateA == GuestProcessManager::State::Running);
    assert(stateB == GuestProcessManager::State::Running);

    uint8_t valueA = 0;
    uint8_t valueB = 0;
    assert(processA.addressSpaceUnsafe()->read(sharedVa, &valueA, 1));
    assert(processB.addressSpaceUnsafe()->read(sharedVa, &valueB, 1));
    assert(valueA == 0xA5 && valueB == 0x5A);

    // Stopping A only terminates A's manager record and local sync runtime.
    // B's same-VA page, process state, and event remain independent.
    assert(processA.requestStop());
    assert(!processA.hasAddressSpace());
    assert(processB.hasAddressSpace());
    assert(manager->processState(pidA, stateA));
    assert(manager->processState(pidB, stateB));
    assert(stateA == GuestProcessManager::State::Exited);
    assert(stateB == GuestProcessManager::State::Running);
    assert(processB.addressSpaceUnsafe()->read(sharedVa, &valueB, 1));
    assert(valueB == 0x5A);
    assert(!objectB->isSignaled());
    assert(processB.withSyncRuntime([&](auto& runtime) { return runtime.handleTable().get(eventB, objectB); }) ==
           GuestProcessHandleTable::Result::Success);

    // Terminal manager identities remain queryable until owner reclamation.
    assert(manager->processCount() == 2);
    processA.reset();
    assert(manager->processCount() == 1);
    assert(processB.hasAddressSpace());
    assert(processB.requestStop());
    assert(!processB.hasAddressSpace());
    processB.reset();
    assert(manager->processCount() == 0);
}

void testConcurrentProcessManagerLifecycleStress() {
    using peanuts::runtime::GuestProcessManager;
    using peanuts::runtime::GuestProcessToken;

    auto manager = std::make_shared<GuestProcessManager>();
    auto unrelatedManager = std::make_shared<GuestProcessManager>();
    constexpr size_t workerCount = 8;
    constexpr size_t processesPerWorker = 64;
    constexpr size_t contenders = 16;

    // Many threads allocate process IDs concurrently against one manager.
    // The move-only owner token is retained by the creating worker.
    std::vector<std::vector<GuestProcessToken>> workerTokens(workerCount);
    std::vector<std::thread> workers;
    std::atomic<bool> creationFailed{false};
    workers.reserve(workerCount);
    for (size_t worker = 0; worker < workerCount; ++worker) {
        workers.emplace_back([&, worker] {
            auto& tokens = workerTokens[worker];
            tokens.reserve(processesPerWorker);
            for (size_t i = 0; i < processesPerWorker; ++i) {
                GuestProcessToken token;
                if (!manager->createProcess(token) || !token) {
                    creationFailed.store(true, std::memory_order_relaxed);
                    return;
                }
                const uint64_t processId = token.processId();
                GuestProcessManager::State state{};
                if (!manager->processState(processId, state) ||
                    state != GuestProcessManager::State::Created) {
                    creationFailed.store(true, std::memory_order_relaxed);
                    return;
                }
                tokens.push_back(std::move(token));
            }
        });
    }
    for (auto& worker : workers) worker.join();
    assert(!creationFailed.load(std::memory_order_relaxed));

    std::vector<uint64_t> allPids;
    allPids.reserve(workerCount * processesPerWorker);
    std::unordered_set<uint64_t> uniquePids;
    uniquePids.reserve(workerCount * processesPerWorker);
    for (const auto& tokens : workerTokens) {
        for (const auto& token : tokens) {
            assert(token);
            const uint64_t processId = token.processId();
            allPids.push_back(processId);
            assert(uniquePids.insert(processId).second);
        }
    }
    assert(allPids.size() == workerCount * processesPerWorker);
    assert(manager->processCount() == allPids.size());

    // A foreign manager cannot mutate a record, even when given the actual
    // owner's token. Numeric IDs are diagnostics, not lifecycle authority.
    assert(!unrelatedManager->startProcess(workerTokens.front().front()));
    assert(!unrelatedManager->terminateProcess(workerTokens.front().front()));
    assert(!unrelatedManager->releaseProcess(workerTokens.front().front()));
    GuestProcessManager::State foreignState{};
    assert(!unrelatedManager->processState(allPids.front(), foreignState));

    // Two independent managers racing to initialize the exact same empty
    // output token must not both publish ownership into that shared object.
    GuestProcessManager firstManager;
    GuestProcessManager secondManager;
    GuestProcessToken contestedOutput;
    std::atomic<size_t> tokenCreatorsReady{0};
    std::atomic<bool> tokenCreatorsStart{false};
    std::atomic<size_t> tokenCreateSuccesses{0};
    std::thread firstCreator([&] {
        tokenCreatorsReady.fetch_add(1, std::memory_order_release);
        while (!tokenCreatorsStart.load(std::memory_order_acquire))
            std::this_thread::yield();
        if (firstManager.createProcess(contestedOutput))
            tokenCreateSuccesses.fetch_add(1, std::memory_order_relaxed);
    });
    std::thread secondCreator([&] {
        tokenCreatorsReady.fetch_add(1, std::memory_order_release);
        while (!tokenCreatorsStart.load(std::memory_order_acquire))
            std::this_thread::yield();
        if (secondManager.createProcess(contestedOutput))
            tokenCreateSuccesses.fetch_add(1, std::memory_order_relaxed);
    });
    while (tokenCreatorsReady.load(std::memory_order_acquire) != 2)
        std::this_thread::yield();
    tokenCreatorsStart.store(true, std::memory_order_release);
    firstCreator.join();
    secondCreator.join();
    assert(tokenCreateSuccesses.load(std::memory_order_relaxed) == 1);
    const uint64_t contestedPid = contestedOutput.processId();
    assert(contestedPid != 0);
    GuestProcessManager::State firstState{};
    GuestProcessManager::State secondState{};
    const bool firstOwns = firstManager.processState(contestedPid, firstState);
    const bool secondOwns = secondManager.processState(contestedPid, secondState);
    assert(firstOwns != secondOwns);
    if (firstOwns) {
        assert(firstState == GuestProcessManager::State::Created);
        assert(firstManager.startProcess(contestedOutput));
        assert(firstManager.terminateProcess(contestedOutput));
        assert(firstManager.releaseProcess(contestedOutput));
        assert(firstManager.processCount() == 0);
    } else {
        assert(secondState == GuestProcessManager::State::Created);
        assert(secondManager.startProcess(contestedOutput));
        assert(secondManager.terminateProcess(contestedOutput));
        assert(secondManager.releaseProcess(contestedOutput));
        assert(secondManager.processCount() == 0);
    }
    assert(!contestedOutput);

    // A Created record is not reclaimable while its owner is preparing it.
    assert(!manager->releaseProcess(workerTokens.front().front()));

    // Different processes can move through the lifecycle concurrently.
    workers.clear();
    creationFailed.store(false, std::memory_order_relaxed);
    for (size_t worker = 0; worker < workerCount; ++worker) {
        workers.emplace_back([&, worker] {
            for (auto& token : workerTokens[worker]) {
                const uint64_t processId = token.processId();
                GuestProcessManager::State state{};
                if (!manager->startProcess(token) ||
                    !manager->processState(processId, state) ||
                    state != GuestProcessManager::State::Running ||
                    manager->releaseProcess(token) ||
                    !manager->terminateProcess(token) ||
                    !manager->processState(processId, state) ||
                    state != GuestProcessManager::State::Exited ||
                    !manager->releaseProcess(token) || token ||
                    manager->processState(processId, state)) {
                    creationFailed.store(true, std::memory_order_relaxed);
                    return;
                }
            }
        });
    }
    for (auto& worker : workers) worker.join();
    assert(!creationFailed.load(std::memory_order_relaxed));
    assert(manager->processCount() == 0);

    // Contend on one token. Exactly one caller wins each transition.
    GuestProcessToken raceToken;
    assert(manager->createProcess(raceToken));
    const uint64_t racePid = raceToken.processId();

    auto contend = [&](auto operation) {
        std::atomic<size_t> ready{0};
        std::atomic<size_t> successes{0};
        std::atomic<bool> start{false};
        std::vector<std::thread> racers;
        racers.reserve(contenders);
        for (size_t i = 0; i < contenders; ++i) {
            racers.emplace_back([&] {
                ready.fetch_add(1, std::memory_order_release);
                while (!start.load(std::memory_order_acquire))
                    std::this_thread::yield();
                if (operation())
                    successes.fetch_add(1, std::memory_order_relaxed);
            });
        }
        while (ready.load(std::memory_order_acquire) != contenders)
            std::this_thread::yield();
        start.store(true, std::memory_order_release);
        for (auto& racer : racers) racer.join();
        return successes.load(std::memory_order_relaxed);
    };

    assert(contend([&] { return manager->startProcess(raceToken); }) == 1);
    GuestProcessManager::State raceState{};
    assert(manager->processState(racePid, raceState));
    assert(raceState == GuestProcessManager::State::Running);
    assert(!manager->releaseProcess(raceToken));
    assert(contend([&] { return manager->terminateProcess(raceToken); }) == 1);
    assert(manager->processState(racePid, raceState));
    assert(raceState == GuestProcessManager::State::Exited);
    assert(contend([&] { return manager->releaseProcess(raceToken); }) == 1);
    assert(!raceToken);
    assert(!manager->processState(racePid, raceState));
    assert(manager->processCount() == 0);
}

void testConcurrentExecutorLifecycleIsolation() {
    using peanuts::runtime::GuestProcessExecutor;
    using peanuts::runtime::GuestProcessManager;

    constexpr size_t workerCount = 4;
    constexpr size_t cyclesPerWorker = 12;
    auto manager = std::make_shared<GuestProcessManager>();
    std::vector<std::vector<uint64_t>> workerPids(workerCount);
    std::vector<std::thread> workers;
    std::atomic<bool> failed{false};
    workers.reserve(workerCount);

    // Each worker drives a private executor through repeated create/start/stop/
    // reset cycles while all executors share one process identity registry.
    for (size_t worker = 0; worker < workerCount; ++worker) {
        workers.emplace_back([&, worker] {
            auto& ids = workerPids[worker];
            ids.reserve(cyclesPerWorker);
            GuestProcessExecutor process(manager);
            for (size_t cycle = 0; cycle < cyclesPerWorker; ++cycle) {
                if (!process.create(
                        std::make_unique<MappedGuestAddressSpace>(4096))) {
                    failed.store(true, std::memory_order_relaxed);
                    return;
                }
                const uint64_t processId = process.processId();
                if (processId == 0 ||
                    !process.beginLoading() || !process.finishLoading()) {
                    failed.store(true, std::memory_order_relaxed);
                    return;
                }
                GuestProcessManager::State state{};
                if (!manager->processState(processId, state) ||
                    state != GuestProcessManager::State::Running ||
                    !process.requestStop() ||
                    process.hasAddressSpace() ||
                    !manager->processState(processId, state) ||
                    state != GuestProcessManager::State::Exited) {
                    failed.store(true, std::memory_order_relaxed);
                    return;
                }
                ids.push_back(processId);
                process.reset();
                if (manager->processState(processId, state)) {
                    failed.store(true, std::memory_order_relaxed);
                    return;
                }
            }
        });
    }
    for (auto& worker : workers) worker.join();
    assert(!failed.load(std::memory_order_relaxed));

    std::unordered_set<uint64_t> uniquePids;
    uniquePids.reserve(workerCount * cyclesPerWorker);
    size_t total = 0;
    for (const auto& ids : workerPids) {
        total += ids.size();
        for (const uint64_t processId : ids)
            assert(uniquePids.insert(processId).second);
    }
    assert(total == workerCount * cyclesPerWorker);
    assert(manager->processCount() == 0);
}

void testConcurrentCallsOnSingleExecutorAreSerialized() {
    using peanuts::runtime::GuestProcessExecutor;
    using peanuts::runtime::GuestProcessManager;
    constexpr size_t contenders = 16;
    constexpr size_t guestThreads = 8;

    auto manager = std::make_shared<GuestProcessManager>();
    GuestProcessExecutor process(manager);
    // Keep the translated block and its next guest boundary mapped.
    // Dynarmic accounts ticks when the block exits, so NOP + B +4 is a
    // deterministic two-instruction slice; the SVC at the target is not run.
    const std::array<uint8_t, 12> guestSliceCode{{
        0x1F, 0x20, 0x03, 0xD5, // NOP
        0x01, 0x00, 0x00, 0x14, // B +4: end the translated block
        0x01, 0x00, 0x00, 0xD4, // SVC #0: mapped next boundary
    }};
    const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;

    auto raceBoolCalls = [&](auto operation) {
        std::vector<uint8_t> successes(contenders, 0);
        std::atomic<size_t> ready{0};
        std::atomic<bool> start{false};
        std::vector<std::thread> workers;
        workers.reserve(contenders);
        for (size_t i = 0; i < contenders; ++i) {
            workers.emplace_back([&, i] {
                ready.fetch_add(1, std::memory_order_release);
                while (!start.load(std::memory_order_acquire))
                    std::this_thread::yield();
                successes[i] = operation(i) ? 1 : 0;
            });
        }
        while (ready.load(std::memory_order_acquire) != contenders)
            std::this_thread::yield();
        start.store(true, std::memory_order_release);
        for (auto& worker : workers) worker.join();
        size_t total = 0;
        for (const uint8_t success : successes) total += success;
        return total;
    };

    // Exactly one concurrent create wins. Losing calls must not partially
    // initialize another address space, overwrite the owner token, or reset
    // the winner's process.
    assert(raceBoolCalls([&](size_t) {
        auto memory = std::make_unique<MappedGuestAddressSpace>(64 * 1024);
        if (!memory->map(0x1000, guestSliceCode.size(), rx, guestSliceCode.data())) return false;
        return process.create(std::move(memory));
    }) == 1);
    const uint64_t processId = process.processId();
    assert(processId != 0 && manager->processCount() == 1);

    assert(raceBoolCalls([&](size_t) { return process.beginLoading(); }) == 1);
    assert(raceBoolCalls([&](size_t) { return process.finishLoading(); }) == 1);
    GuestProcessManager::State managerState{};
    assert(manager->processState(processId, managerState));
    assert(managerState == GuestProcessManager::State::Running);

    // Repeated parallel thread creation is serialized around TLS allocation,
    // processor-slot acquisition, JIT adapter publication, and sync handles.
    std::atomic<bool> addFailed{false};
    std::vector<std::thread> adders;
    adders.reserve(guestThreads);
    for (size_t i = 0; i < guestThreads; ++i) {
        adders.emplace_back([&, i] {
            if (!process.addThread(300 + i, initialState(0x1000)))
                addFailed.store(true, std::memory_order_relaxed);
        });
    }
    for (auto& adder : adders) adder.join();
    assert(!addFailed.load(std::memory_order_relaxed));
    assert(process.threadCount() == guestThreads);
    assert(process.activeAdapterCount() == guestThreads);
    assert(process.activeProcessorSlotCount() == guestThreads);
    assert(process.threadLocalRegionCount() == guestThreads);

    // Concurrent execution calls on separate guest threads are serialized at
    // the executor boundary. Each bounded slice executes NOP + B +4 and
    // yields at the two-tick block boundary without racing session state or
    // adapter/monitor bookkeeping.
    std::array<ExitRecord, guestThreads> sliceResults{};
    std::vector<std::thread> runners;
    runners.reserve(guestThreads);
    for (size_t i = 0; i < guestThreads; ++i) {
        runners.emplace_back([&, i] {
            sliceResults[i] = process.runSlice(300 + i, 2);
        });
    }
    for (auto& runner : runners) runner.join();
    for (size_t i = 0; i < sliceResults.size(); ++i) {
        assert(sliceResults[i].kind == ExitKind::SliceBudgetExhausted);
        GuestProcessExecutor::ThreadRecord saved{};
        assert(process.thread(300 + i, saved));
        assert(saved.state == GuestProcessExecutor::Session::ThreadState::Ready);
        assert(saved.context.pc == 0x1008);
    }

    // Reader/query calls and scoped sync-runtime operations also enter via
    // the executor lock when using the scoped callback interface.
    std::atomic<bool> readerFailed{false};
    std::vector<std::thread> readers;
    readers.reserve(contenders);
    for (size_t i = 0; i < contenders; ++i) {
        readers.emplace_back([&] {
            for (size_t iteration = 0; iteration < 128; ++iteration) {
                if (process.state() != GuestProcessExecutor::Session::State::Ready ||
                    process.threadCount() != guestThreads ||
                    process.withSyncRuntime([](auto& runtime) {
                        return runtime.handleCount();
                    }) != guestThreads) {
                    readerFailed.store(true, std::memory_order_relaxed);
                    return;
                }
            }
        });
    }
    for (auto& reader : readers) reader.join();
    assert(!readerFailed.load(std::memory_order_relaxed));

    // Concurrent termination and reap operations must not double-release a
    // TLS slot, processor slot, adapter, or session record.
    std::atomic<bool> terminateFailed{false};
    std::vector<std::thread> terminators;
    terminators.reserve(guestThreads);
    for (size_t i = 0; i < guestThreads; ++i) {
        terminators.emplace_back([&, i] {
            if (!process.terminateThread(300 + i))
                terminateFailed.store(true, std::memory_order_relaxed);
        });
    }
    for (auto& terminator : terminators) terminator.join();
    assert(!terminateFailed.load(std::memory_order_relaxed));
    assert(process.liveThreadCount() == 0);
    assert(process.activeAdapterCount() == 0);
    assert(process.activeProcessorSlotCount() == 0);
    assert(process.threadLocalRegionCount() == 0);

    std::atomic<bool> reapFailed{false};
    std::vector<std::thread> reapers;
    reapers.reserve(guestThreads);
    for (size_t i = 0; i < guestThreads; ++i) {
        reapers.emplace_back([&, i] {
            if (!process.reapExitedThread(300 + i))
                reapFailed.store(true, std::memory_order_relaxed);
        });
    }
    for (auto& reaper : reapers) reaper.join();
    assert(!reapFailed.load(std::memory_order_relaxed));
    assert(process.threadCount() == 0);

    // Stop is one successful transition; all concurrent losers leave the
    // stopped executor untouched. Repeated reset calls are idempotent.
    assert(raceBoolCalls([&](size_t) { return process.requestStop(); }) == 1);
    assert(process.state() == GuestProcessExecutor::Session::State::Stopped);
    assert(manager->processState(processId, managerState));
    assert(managerState == GuestProcessManager::State::Exited);
    std::atomic<bool> stopScopedReader{false};
    std::atomic<bool> scopedReaderFailed{false};
    std::thread scopedReader([&] {
        while (!stopScopedReader.load(std::memory_order_acquire)) {
            bool callbackRan = false;
            const bool addressSpaceWasPresent = process.withAddressSpace(
                [&](GuestAddressSpace&) { callbackRan = true; });
            if (addressSpaceWasPresent != callbackRan) {
                scopedReaderFailed.store(true, std::memory_order_relaxed);
                return;
            }
            (void)process.withSyncRuntime(
                [](auto& runtime) { return runtime.handleCount(); });
            (void)process.state();
            (void)process.processId();
        }
    });

    std::vector<std::thread> resetters;
    resetters.reserve(contenders);
    for (size_t i = 0; i < contenders; ++i)
        resetters.emplace_back([&] { process.reset(); });
    for (auto& resetter : resetters) resetter.join();
    stopScopedReader.store(true, std::memory_order_release);
    scopedReader.join();
    assert(!scopedReaderFailed.load(std::memory_order_relaxed));
    assert(process.state() == GuestProcessExecutor::Session::State::Empty);
    assert(process.processId() == 0);
    assert(manager->processCount() == 0);
}

void testExecutorFaultIsTerminalAndPreservesFaultContext() {
    using peanuts::runtime::GuestProcessExecutor;
    using peanuts::runtime::GuestProcessSyncRuntime;
    using peanuts::runtime::GuestProcessHandleTable;
    using peanuts::runtime::GuestThreadSyncObject;
    using Session = peanuts::runtime::GuestProcessSession;

    auto memory = std::make_unique<MappedGuestAddressSpace>(8192);
    std::array<uint8_t, 8> code{};
    put32(code, 0, 0xf9400020); // LDR X0, [X1] -> unmapped guest address
    put32(code, 4, 0xd4000001);
    assert(memory->map(0x9000, code.size(), GuestMemoryPermission::Read |
                       GuestMemoryPermission::Execute, code.data()));

    GuestProcessExecutor process;
    assert(process.create(std::move(memory)));
    assert(process.beginLoading() && process.finishLoading());
    auto initial = initialState(0x9000);
    initial.x[1] = 0xdead0000;
    assert(process.addThread(21, initial));
    auto sibling = initialState(0x9000);
    sibling.x[1] = 0xdead1000;
    assert(process.addThread(22, sibling));

    GuestProcessSyncRuntime::Handle faultHandle = 0, siblingHandle = 0;
    assert(process.guestThreadHandle(21, faultHandle));
    assert(process.guestThreadHandle(22, siblingHandle));
    GuestProcessSyncRuntime::Handle pendingEvent = 0;
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.createEvent(pendingEvent); }));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.waitSynchronization(
        22, {pendingEvent}, 0x1000, -1); }).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.signalObject(pendingEvent); }));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.queuedCompletionCount(); }) == 1);
    assert(process.hasExclusiveMonitor());
    assert(process.activeAdapterCount() == 2);
    assert(process.activeProcessorSlotCount() == 2);

    const auto exit = process.runSlice(21, 100);
    assert(exit.kind == ExitKind::MemoryFault);
    assert(exit.faultAddress == 0xdead0000);
    assert(process.state() == Session::State::Faulted);
    // A process fault is terminal for every execution resource. Wait completions
    // cannot be delivered after the process has faulted; process-owned thread
    // objects remain valid/signaled until their handles are explicitly closed.
    assert(process.activeAdapterCount() == 0);
    assert(process.activeProcessorSlotCount() == 0);
    assert(process.pendingSvcDispatchGuardCount() == 0);
    assert(!process.hasExclusiveMonitor());
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.pendingWaitCount(); }) == 0);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.queuedCompletionCount(); }) == 0);
    for (const auto handle : {faultHandle, siblingHandle}) {
        std::shared_ptr<GuestThreadSyncObject> object;
        assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleTable().getThread(handle, object); }) ==
               GuestProcessHandleTable::Result::Success);
        assert(object->isSignaled());
    }
    const auto afterFaultWait = process.withSyncRuntime([&](auto& runtime) { return runtime.waitSynchronization(
        22, {pendingEvent}, 0x1004, -1); });
    assert(afterFaultWait.disposition ==
           GuestProcessSyncRuntime::WaitDisposition::InvalidState);

    Session::ThreadRecord saved{};
    assert(process.thread(21, saved));
    assert(saved.state == Session::ThreadState::Faulted);
    assert(saved.lastExit.kind == ExitKind::MemoryFault);
    assert(saved.lastExit.faultAddress == 0xdead0000);
    assert(saved.context.x[1] == 0xdead0000);
    // Dynarmic's callback PC and the post-halt saved PC are separate
    // snapshots; validate each against the known faulting instruction window
    // instead of assuming the backend leaves them numerically identical.
    assert(exit.guestPc >= 0x9000 && exit.guestPc < 0x9008);
    assert((exit.guestPc & 3u) == 0);
    assert(saved.context.pc >= 0x9000 && saved.context.pc < 0x9008);
    assert((saved.context.pc & 3u) == 0);

    // A terminal guest fault cannot be rewritten as a clean stop or rerun.
    assert(!process.requestStop());
    assert(process.runSlice(21, 100).kind == ExitKind::InvalidRequest);
    assert(process.state() == Session::State::Faulted);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(faultHandle); }));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(siblingHandle); }));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(pendingEvent); }));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) == 0);
    process.reset();
    assert(process.state() == Session::State::Empty);
    assert(!process.hasExclusiveMonitor());
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) == 0);

    // A faulted executor can be reused only after reset; the process-owned
    // monitor is newly constructed and no old thread handle survives.
    auto freshMemory = std::make_unique<MappedGuestAddressSpace>(8192);
    std::array<uint8_t, 4> freshCode{};
    put32(freshCode, 0, 0xd4000001); // SVC #0
    assert(freshMemory->map(0x9100, freshCode.size(),
        GuestMemoryPermission::Read | GuestMemoryPermission::Execute, freshCode.data()));
    assert(process.create(std::move(freshMemory)));
    assert(process.hasExclusiveMonitor());
    assert(process.beginLoading() && process.finishLoading());
    assert(process.addThread(23, initialState(0x9100)));
    assert(process.activeAdapterCount() == 1);
    process.reset();
    assert(!process.hasExclusiveMonitor() && process.activeAdapterCount() == 0);
}

void testRepeatedExecutorSlicesAndCleanup() {
    using peanuts::runtime::GuestProcessExecutor;
    using peanuts::runtime::GuestProcessSyncRuntime;
    using peanuts::runtime::GuestProcessHandleTable;
    using peanuts::runtime::GuestThreadSyncObject;
    using Session = peanuts::runtime::GuestProcessSession;

    GuestProcessExecutor process;
    for (uint64_t iteration = 0; iteration < 2; ++iteration) {
        auto memory = std::make_unique<MappedGuestAddressSpace>(8192);
        std::array<uint8_t, 16> code{};
        put32(code, 0, 0xd2800540);  // MOVZ X0, #42
        put32(code, 4, 0xd4000001);  // SVC #0: diagnostic boundary
        put32(code, 8, 0xd2800121);  // MOVZ X1, #9
        put32(code, 12, 0xd4000001); // SVC #0: second diagnostic boundary
        assert(memory->map(0xa000, code.size(), GuestMemoryPermission::Read |
                           GuestMemoryPermission::Execute, code.data()));

        assert(process.create(std::move(memory)));
        assert(process.hasExclusiveMonitor());
        assert(process.beginLoading() && process.finishLoading());
        assert(process.addThread(31 + iteration, initialState(0xa000)));
        assert(process.registerSvcHandler(
            0, "unit-test fixture only: acknowledge diagnostic SVC boundary",
            [](GuestSvcContext&) { return GuestSvcDisposition::Handled; }));
        GuestProcessSyncRuntime::Handle stopHandle = 0;
        assert(process.guestThreadHandle(31 + iteration, stopHandle));

        auto exit = process.runSlice(31 + iteration, 100);
        assert(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0);
        assert(process.dispatchSvc(31 + iteration, exit).disposition ==
               GuestSvcDisposition::Handled);
        Session::ThreadRecord saved{};
        assert(process.thread(31 + iteration, saved));
        assert(saved.state == Session::ThreadState::Ready);
        assert(saved.context.x[0] == 42);
        assert(saved.context.x[1] == 0);
        assert(saved.context.pc == 0xa008);
        assert(process.state() == Session::State::Ready);

        // A second slice must restore the saved context and retain X0.
        exit = process.runSlice(31 + iteration, 100);
        assert(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0);
        assert(process.dispatchSvc(31 + iteration, exit).disposition ==
               GuestSvcDisposition::Handled);
        assert(process.thread(31 + iteration, saved));
        assert(saved.state == Session::ThreadState::Ready);
        assert(saved.context.x[0] == 42);
        assert(saved.context.x[1] == 9);
        assert(saved.context.pc == 0xa010);

        // SVC #0 is not a process-exit ABI; the host explicitly requests shutdown.
        assert(process.requestStop());
        assert(process.state() == Session::State::Stopped);
        assert(process.activeAdapterCount() == 0);
        assert(process.activeProcessorSlotCount() == 0);
        assert(process.pendingSvcDispatchGuardCount() == 0);
        assert(!process.hasExclusiveMonitor());
        std::shared_ptr<GuestThreadSyncObject> stoppedObject;
        assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleTable().getThread(stopHandle, stoppedObject); }) ==
               GuestProcessHandleTable::Result::Success);
        assert(stoppedObject->isSignaled());
        assert(process.runSlice(31 + iteration, 100).kind == ExitKind::InvalidRequest);
        assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(stopHandle); }));
        assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) == 0);
        process.reset();
        assert(process.state() == Session::State::Empty);
        assert(!process.thread(31 + iteration, saved));
    }
}

void testSessionOwnedExecutor() {
    using peanuts::runtime::GuestProcessExecutor;
    auto memory = std::make_unique<MappedGuestAddressSpace>(8192);
    std::array<uint8_t, 8> code{};
    put32(code, 0, 0xd2800540); // MOVZ X0, #42
    put32(code, 4, 0xd4000001); // SVC #0
    assert(memory->map(0x8000, code.size(), GuestMemoryPermission::Read |
                       GuestMemoryPermission::Execute, code.data()));
    GuestProcessExecutor process;
    assert(process.create(std::move(memory)));
    assert(process.beginLoading() && process.finishLoading());
    assert(process.addThread(11, initialState(0x8000)));

    // Invalid requests are not guest exits and must not mutate process state.
    assert(process.runSlice(999, 100).kind == ExitKind::InvalidRequest);
    assert(process.runSlice(11, 0).kind == ExitKind::InvalidRequest);
    peanuts::runtime::GuestProcessSession::ThreadRecord beforeRun{};
    assert(process.thread(11, beforeRun));
    assert(beforeRun.state == peanuts::runtime::GuestProcessSession::ThreadState::Ready);
    assert(process.state() == peanuts::runtime::GuestProcessSession::State::Ready);

    const auto exit = process.runSlice(11, 100);
    assert(exit.kind == ExitKind::SupervisorCall);
    peanuts::runtime::GuestProcessSession::ThreadRecord saved{};
    assert(process.thread(11, saved));
    assert(saved.context.x[0] == 42 && saved.context.pc == 0x8008);
    assert(process.state() == peanuts::runtime::GuestProcessSession::State::Ready);
    assert(process.requestStop());
    assert(process.state() == peanuts::runtime::GuestProcessSession::State::Stopped);
    process.reset();
}


std::vector<uint8_t> makeStaticElf(uint16_t resultValue) {
    std::vector<uint8_t> elf(0x1008, 0);
    elf[0] = 0x7f; elf[1] = 'E'; elf[2] = 'L'; elf[3] = 'F';
    elf[4] = 2; elf[5] = 1; elf[6] = 1;
    auto p16 = [&](size_t o, uint16_t v) { elf[o] = uint8_t(v); elf[o+1] = uint8_t(v >> 8); };
    auto p32 = [&](size_t o, uint32_t v) { for (size_t i=0;i<4;++i) elf[o+i]=uint8_t(v>>(8*i)); };
    auto p64 = [&](size_t o, uint64_t v) { for (size_t i=0;i<8;++i) elf[o+i]=uint8_t(v>>(8*i)); };
    p16(16,2); p16(18,183); p32(20,1); p64(24,0x10000); p64(32,64);
    p16(52,64); p16(54,56); p16(56,1);
    p32(64,1); p32(68,5); p64(72,0x1000); p64(80,0x10000);
    p64(96,8); p64(104,0x1000); p64(112,0x1000);
    p32(0x1000,0xd2800000u | (uint32_t(resultValue) << 5)); // MOVZ X0, #imm
    p32(0x1004,0xd4000001u); // diagnostic SVC #0
    return elf;
}


std::vector<uint8_t> makeTwoSegmentMemoryElf() {
    std::vector<uint8_t> elf(0x2004, 0);
    elf[0]=0x7f; elf[1]='E'; elf[2]='L'; elf[3]='F';
    elf[4]=2; elf[5]=1; elf[6]=1;
    auto p16=[&](size_t o,uint16_t v){elf[o]=uint8_t(v);elf[o+1]=uint8_t(v>>8);};
    auto p32=[&](size_t o,uint32_t v){for(size_t i=0;i<4;++i)elf[o+i]=uint8_t(v>>(8*i));};
    auto p64=[&](size_t o,uint64_t v){for(size_t i=0;i<8;++i)elf[o+i]=uint8_t(v>>(8*i));};
    p16(16,2); p16(18,183); p32(20,1); p64(24,0x10000); p64(32,64);
    p16(52,64); p16(54,56); p16(56,2);
    // RX code segment at 0x10000.
    p32(64,1); p32(68,5); p64(72,0x1000); p64(80,0x10000);
    p64(96,8); p64(104,0x1000); p64(112,0x1000);
    p32(0x1000,0xd2800540); p32(0x1004,0xd4000001);
    // RW data segment at 0x12000; remainder is BSS.
    p32(120,1); p32(124,6); p64(128,0x2000); p64(136,0x12000);
    p64(144,0); p64(152,4); p64(160,0x1000);
    p64(168,0x1000); p32(0x2000,0x12345678);
    return elf;
}

void testElfLoadedProcessMemoryIntegration() {
    using peanuts::runtime::GuestProcessExecutor;
    auto image=makeTwoSegmentMemoryElf();
    auto memory=std::make_unique<MappedGuestAddressSpace>(4*1024*1024);
    peanuts::runtime::StaticElfLoadResult loaded{};
    std::string error;
    assert(peanuts::runtime::loadStaticElf64Aarch64(
        image.data(),image.size(),*memory,loaded,&error));
    assert(loaded.entryPoint==0x10000 && loaded.segmentCount==2);
    assert(memory->mappingCount()==3); // two PT_LOAD regions plus stack

    GuestProcessExecutor process;
    assert(process.create(std::move(memory)));
    assert(process.beginLoading() && process.finishLoading());
    auto* guest=process.addressSpaceUnsafe();
    assert(guest!=nullptr);

    uint32_t instruction=0;
    assert(guest->fetchCode(loaded.entryPoint,instruction));
    assert(instruction==0xd2800540);
    const uint8_t patch=0;
    assert(!guest->write(loaded.entryPoint,&patch,1)); // RX cannot be written
    assert(!guest->fetchCode(0x12000,instruction)); // RW data is NX

    uint8_t data[4]{};
    assert(guest->read(0x12000,data,sizeof(data)));
    assert(data[0]==0x78 && data[1]==0x56 && data[2]==0x34 && data[3]==0x12);
    const uint8_t changed[4]={9,8,7,6};
    assert(guest->write(0x12000,changed,sizeof(changed)));
    assert(guest->read(0x12000,data,sizeof(data)));
    assert(std::memcmp(data,changed,sizeof(data))==0);

    uint8_t bss[16];
    std::memset(bss,0xff,sizeof(bss));
    assert(guest->read(0x12004,bss,sizeof(bss)));
    const uint8_t zeroes[16]{};
    assert(std::memcmp(bss,zeroes,sizeof(bss))==0);
    assert(guest->write(0x12004,changed,sizeof(changed)));

    uint8_t stackByte=0x5a, stackRead=0;
    assert(guest->write(loaded.stackPointer-16,&stackByte,1));
    assert(guest->read(loaded.stackPointer-16,&stackRead,1) && stackRead==stackByte);
    assert(!guest->fetchCode(loaded.stackPointer-4,instruction)); // stack is NX

    assert(process.addThread(77,initialState(loaded.entryPoint)));
    const auto exit=process.runSlice(77,100);
    assert(exit.kind==peanuts::cpu::ExitKind::SupervisorCall && exit.svcNumber==0);
    GuestProcessExecutor::ThreadRecord saved{};
    assert(process.thread(77,saved));
    assert(saved.context.x[0]==42 && saved.context.pc==loaded.entryPoint+8);
    assert(process.requestStop());
    process.reset();
    assert(!process.hasAddressSpace() && process.threadCount()==0);
}

void testRepeatedStaticElfProcessIsolation() {
    using peanuts::runtime::GuestProcessExecutor;
    using Session = peanuts::runtime::GuestProcessSession;
    GuestProcessExecutor process;
    constexpr uint64_t cycles = 32;
    for (uint64_t i = 0; i < cycles; ++i) {
        const uint16_t expected = static_cast<uint16_t>(i + 1);
        const auto elf = makeStaticElf(expected);
        auto memory = std::make_unique<MappedGuestAddressSpace>(2 * 1024 * 1024);
        peanuts::runtime::StaticElfLoadResult loaded{};
        std::string error;
        assert(peanuts::runtime::loadStaticElf64Aarch64(
            elf.data(), elf.size(), *memory, loaded, &error));
        assert(loaded.segmentCount == 1 && loaded.mappedImageBytes == 4096);
        assert(memory->mappedBytes() == 4096 + 1024 * 1024);
        assert(process.create(std::move(memory)));
        assert(process.beginLoading() && process.finishLoading());
        auto state = initialState(loaded.entryPoint);
        state.sp = loaded.stackPointer;
        assert(process.addThread(1, state));
        const auto exit = process.runSlice(1, 100);
        assert(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0);
        Session::ThreadRecord saved{};
        assert(process.thread(1, saved));
        assert(saved.context.x[0] == expected);
        assert(saved.context.pc == loaded.entryPoint + 8);
        assert(process.requestStop());
        assert(process.state() == Session::State::Stopped);
        process.reset();
        assert(process.state() == Session::State::Empty);
        assert(!process.hasAddressSpace());
        assert(process.threadCount() == 0);
        assert(!process.thread(1, saved));
    }
}




void testCooperativeSynchronizationDomain() {
    using peanuts::runtime::CooperativeSyncDomain;
    CooperativeSyncDomain sync;

    // Mutex ownership, contention, FIFO handoff, wrong-owner rejection and self-deadlock.
    assert(sync.lockMutex(1, 101) == CooperativeSyncDomain::LockResult::Acquired);
    assert(sync.lockMutex(1, 101) == CooperativeSyncDomain::LockResult::Deadlock);
    assert(sync.lockMutex(1, 102) == CooperativeSyncDomain::LockResult::Blocked);
    assert(sync.lockMutex(1, 103) == CooperativeSyncDomain::LockResult::Blocked);
    assert(sync.isBlocked(102) && sync.isBlocked(103));
    assert(!sync.unlockMutex(1, 999).ok);
    auto wake = sync.unlockMutex(1, 101);
    assert(wake.ok && wake.threadId == 102);
    assert(sync.mutexOwner(1) == 102 && !sync.isBlocked(102));
    wake = sync.unlockMutex(1, 102);
    assert(wake.ok && wake.threadId == 103);
    assert(sync.mutexOwner(1) == 103);
    wake = sync.unlockMutex(1, 103);
    assert(wake.ok && wake.threadId == 0 && sync.mutexOwner(1) == 0);

    // Detect a two-thread wait-for cycle instead of leaving both threads blocked.
    assert(sync.lockMutex(10, 201) == CooperativeSyncDomain::LockResult::Acquired);
    assert(sync.lockMutex(11, 202) == CooperativeSyncDomain::LockResult::Acquired);
    assert(sync.lockMutex(11, 201) == CooperativeSyncDomain::LockResult::Blocked);
    assert(sync.lockMutex(10, 202) == CooperativeSyncDomain::LockResult::Deadlock);
    assert(sync.unlockMutex(10, 201).threadId == 0);
    assert(sync.unlockMutex(11, 202).threadId == 201);
    assert(sync.unlockMutex(11, 201).threadId == 0);
    assert(sync.unlockMutex(10, 202).threadId == 0);

    // Condition wait atomically releases the owned mutex and blocks the waiter.
    assert(sync.lockMutex(2, 201) == CooperativeSyncDomain::LockResult::Acquired);
    assert(sync.lockMutex(2, 202) == CooperativeSyncDomain::LockResult::Blocked);
    assert(sync.waitCondition(20, 2, 201));
    assert(sync.isBlocked(201) && !sync.isBlocked(202));
    assert(sync.mutexOwner(2) == 202);
    wake = sync.unlockMutex(2, 202);
    assert(wake.ok && wake.threadId == 0);
    wake = sync.signalCondition(20);
    assert(wake.ok && wake.threadId == 201);
    assert(!sync.isBlocked(201) && sync.mutexOwner(2) == 201);
    assert(sync.conditionWaiterCount(20) == 0);
    assert(sync.unlockMutex(2, 201).ok);

    // If another thread owns the mutex at signal time, the condition waiter
    // moves to the mutex queue and remains blocked until direct handoff.
    assert(sync.lockMutex(3, 301) == CooperativeSyncDomain::LockResult::Acquired);
    assert(sync.waitCondition(30, 3, 301));
    assert(sync.lockMutex(3, 302) == CooperativeSyncDomain::LockResult::Acquired);
    wake = sync.signalCondition(30);
    assert(wake.ok && wake.threadId == 0 && sync.isBlocked(301));
    wake = sync.unlockMutex(3, 302);
    assert(wake.ok && wake.threadId == 301 && !sync.isBlocked(301));
    assert(sync.mutexOwner(3) == 301);
    assert(sync.unlockMutex(3, 301).ok);

    // Explicit cancellation of a condition wait still requires mutex reacquisition.
    assert(sync.lockMutex(4, 401) == CooperativeSyncDomain::LockResult::Acquired);
    assert(sync.waitCondition(40, 4, 401));
    assert(sync.cancelConditionWait(40, 401));
    assert(!sync.isBlocked(401) && sync.mutexOwner(4) == 401);
    assert(!sync.cancelConditionWait(40, 401));
    assert(sync.unlockMutex(4, 401).ok);

    // Serialized aligned 32/64-bit guest-memory atomics with compare/exchange.
    MappedGuestAddressSpace memory(4096);
    assert(memory.map(0x1000, 16, GuestMemoryPermission::Read | GuestMemoryPermission::Write));
    uint64_t value = 0;
    assert(sync.atomicLoad(memory, 0x1000, 4, value) == CooperativeSyncDomain::AtomicResult::Ok && value == 0);
    assert(sync.atomicStore(memory, 0x1000, 4, 7) == CooperativeSyncDomain::AtomicResult::Ok);
    uint64_t expected = 7; bool exchanged = false;
    assert(sync.compareExchange(memory, 0x1000, 4, expected, 9, exchanged) == CooperativeSyncDomain::AtomicResult::Ok);
    assert(exchanged);
    expected = 7;
    assert(sync.compareExchange(memory, 0x1000, 4, expected, 11, exchanged) == CooperativeSyncDomain::AtomicResult::Ok);
    assert(!exchanged && expected == 9);
    assert(sync.atomicStore(memory, 0x1008, 8, 0x1122334455667788ull) == CooperativeSyncDomain::AtomicResult::Ok);
    assert(sync.atomicLoad(memory, 0x1008, 8, value) == CooperativeSyncDomain::AtomicResult::Ok);
    assert(value == 0x1122334455667788ull);
    assert(sync.atomicLoad(memory, 0x1001, 4, value) == CooperativeSyncDomain::AtomicResult::InvalidAddress);
    assert(sync.atomicLoad(memory, 0x1000, 2, value) == CooperativeSyncDomain::AtomicResult::UnsupportedWidth);
    assert(sync.atomicStore(memory, 0x2000, 8, 1) == CooperativeSyncDomain::AtomicResult::InvalidAddress);
}

void testCooperativeGuestThreadsShareProcessMemory() {
    using peanuts::runtime::GuestProcessExecutor;
    using Session = peanuts::runtime::GuestProcessSession;
    auto memory = std::make_unique<MappedGuestAddressSpace>(8192);
    std::array<uint8_t, 64> writer{};
    std::array<uint8_t, 16> reader{};
    std::array<uint8_t, 8> independent{};
    // Writer: X0=42; X1=0xC000; STR X0,[X1]; SVC #0.
    put32(writer, 0, 0xd2800540);
    put32(writer, 4, 0xd2980001);
    put32(writer, 8, 0xf9000020);
    put32(writer, 12, 0xd4000001);
    // Reader: X1=0xC000; LDR X0,[X1]; SVC #0.
    put32(reader, 0, 0xd2980001);
    put32(reader, 4, 0xf9400020);
    put32(reader, 8, 0xd4000001);
    // Independent thread: X0=7; SVC #0.
    put32(independent, 0, 0xd28000e0);
    put32(independent, 4, 0xd4000001);
    const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
    const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
    assert(memory->map(0xB000, writer.size(), rx, writer.data()));
    assert(memory->map(0xB100, reader.size(), rx, reader.data()));
    assert(memory->map(0xB200, independent.size(), rx, independent.data()));
    assert(memory->map(0xC000, 8, rw));

    GuestProcessExecutor process;
    assert(process.create(std::move(memory)));
    assert(process.beginLoading() && process.finishLoading());
    auto thread1 = initialState(0xB000);
    auto thread2 = initialState(0xB100);
    auto thread3 = initialState(0xB200);
    thread1.x[19] = 0x1111;
    thread2.x[19] = 0x2222;
    thread3.x[19] = 0x3333;
    assert(!process.addThread(0, thread1));
    assert(process.addThread(101, thread1));
    assert(process.addThread(102, thread2));
    assert(process.addThread(103, thread3));
    assert(!process.addThread(101, thread1));
    assert(process.threadCount() == 3 && process.liveThreadCount() == 3);

    // Deterministic cooperative round-robin slices: one guest JIT runs at a
    // time, while every thread shares the same process-owned guest memory.
    const auto writerExit = process.runSlice(101, 100);
    assert(writerExit.kind == ExitKind::SupervisorCall && writerExit.svcNumber == 0);
    Session::ThreadRecord writerSaved{};
    assert(process.thread(101, writerSaved));
    assert(writerSaved.state == Session::ThreadState::Ready);
    assert(writerSaved.context.x[0] == 42 && writerSaved.context.x[19] == 0x1111);

    const auto readerExit = process.runSlice(102, 100);
    assert(readerExit.kind == ExitKind::SupervisorCall && readerExit.svcNumber == 0);
    Session::ThreadRecord readerSaved{};
    assert(process.thread(102, readerSaved));
    assert(readerSaved.state == Session::ThreadState::Ready);
    assert(readerSaved.context.x[0] == 42 && readerSaved.context.x[19] == 0x2222);

    const auto independentExit = process.runSlice(103, 100);
    assert(independentExit.kind == ExitKind::SupervisorCall && independentExit.svcNumber == 0);
    Session::ThreadRecord independentSaved{};
    assert(process.thread(103, independentSaved));
    assert(independentSaved.context.x[0] == 7 && independentSaved.context.x[19] == 0x3333);

    // Contexts remain independent after switching between per-thread JITs.
    assert(process.thread(101, writerSaved));
    assert(writerSaved.context.x[0] == 42 && writerSaved.context.pc == 0xB010);
    assert(process.thread(102, readerSaved));
    assert(readerSaved.context.x[0] == 42 && readerSaved.context.pc == 0xB10C);
    assert(process.thread(103, independentSaved));
    assert(independentSaved.context.x[0] == 7 && independentSaved.context.pc == 0xB208);

    // Host-side lifecycle termination is explicit and only allowed when the
    // thread is quiescent. It destroys that thread's JIT, not process memory.
    assert(process.terminateThread(101));
    assert(process.terminateThread(102));
    assert(process.terminateThread(103));
    assert(!process.terminateThread(103));
    assert(process.liveThreadCount() == 0);
    assert(process.threadCount() == 3);
    uint64_t sharedValue = 0;
    uint8_t bytes[8]{};
    assert(process.addressSpaceUnsafe()->read(0xC000, bytes, sizeof(bytes)));
    for (unsigned i = 0; i < 8; ++i) sharedValue |= uint64_t{bytes[i]} << (i * 8);
    assert(sharedValue == 42);
    assert(process.requestStop());
    assert(process.state() == Session::State::Stopped);
    process.reset();
    assert(!process.hasAddressSpace() && process.threadCount() == 0);
}



void testGuestMemoryBudgetExhaustionAndRecovery() {
    using peanuts::cpu::GuestMemoryPermission;
    const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
    constexpr uint64_t base = 0xA00000;
    constexpr int cycles = 64;
    int checks = 0;
    auto check = [&](bool value) { assert(value); ++checks; };
    for (int cycle = 0; cycle < cycles; ++cycle) {
        MappedGuestAddressSpace memory(16);
        const uint8_t seed[12] = {1,2,3,4,5,6,7,8,9,10,11,12};
        check(memory.map(base, sizeof(seed), rw, seed));
        check(!memory.map(base + 0x1000, 8, rw));
        check(memory.mappingCount() == 1 && memory.mappedBytes() == 12);
        uint8_t preserved[12]{};
        check(memory.read(base, preserved, sizeof(preserved)) &&
              std::memcmp(preserved, seed, sizeof(seed)) == 0);
        check(memory.unmap(base));
        check(memory.mappingCount() == 0 && memory.mappedBytes() == 0);
        check(memory.map(base, 8, rw));
        uint8_t fresh[8];
        std::memset(fresh, 0xFF, sizeof(fresh));
        const uint8_t zeroes[8]{};
        check(memory.read(base, fresh, sizeof(fresh)) &&
              std::memcmp(fresh, zeroes, sizeof(zeroes)) == 0);
        check(!memory.map(UINT64_MAX - 3, 8, rw));
        memory.clear();
        check(memory.mappingCount() == 0 && memory.mappedBytes() == 0);
    }
    assert(checks == cycles * 10);
}

void testSparseFourGiBMappingCommitsOnDemandAndReclaims() {
    using peanuts::cpu::GuestMemoryPermission;
    constexpr size_t fourGiB = size_t{4} * 1024u * 1024u * 1024u;
    constexpr uint64_t base = 0x100000000ull;
    MappedGuestAddressSpace memory;
    assert(memory.budgetBytes() == fourGiB);
    assert(memory.map(base, fourGiB,
        GuestMemoryPermission::Read | GuestMemoryPermission::Write));
    assert(memory.mappedBytes() == fourGiB);
    // Mapping a full 4 GiB guest range reserves only page-index metadata.
    assert(memory.committedBytes() == 0);

    std::array<uint8_t, 16> zeroProbe{};
    zeroProbe.fill(0xCC);
    assert(memory.read(base + fourGiB - zeroProbe.size(),
                       zeroProbe.data(), zeroProbe.size()));
    for (uint8_t value : zeroProbe) assert(value == 0);
    assert(memory.committedBytes() == 0);

    const uint8_t value = 0x7B;
    assert(memory.write(base + fourGiB - 1, &value, sizeof(value)));
    assert(memory.committedBytes() == MappedGuestAddressSpace::kBackingPageSize);
    uint8_t observed = 0;
    assert(memory.read(base + fourGiB - 1, &observed, sizeof(observed)));
    assert(observed == value);

    assert(memory.unmap(base));
    assert(memory.mappedBytes() == 0);
    assert(memory.committedBytes() == 0);
    assert(memory.mappingCount() == 0);
}

void testGuestMemoryCrossRegionTransfersAreAtomic() {
    using peanuts::cpu::GuestMemoryPermission;
    const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
    MappedGuestAddressSpace memory(64);
    const uint8_t left[4] = {1, 2, 3, 4};
    const uint8_t right[4] = {5, 6, 7, 8};
    assert(memory.map(0x8000, sizeof(left), rw, left));
    assert(memory.map(0x8004, sizeof(right), GuestMemoryPermission::Read, right));

    uint8_t across[8]{};
    assert(memory.read(0x8000, across, sizeof(across)));
    const uint8_t expected[8] = {1,2,3,4,5,6,7,8};
    assert(std::memcmp(across, expected, sizeof(expected)) == 0);

    const uint8_t replacement[8] = {9,9,9,9,9,9,9,9};
    assert(!memory.write(0x8000, replacement, sizeof(replacement)));
    uint8_t afterWrite[8]{};
    assert(memory.read(0x8000, afterWrite, sizeof(afterWrite)));
    assert(std::memcmp(afterWrite, expected, sizeof(expected)) == 0);

    // A failed multi-region read must not partially overwrite its destination.
    assert(memory.protect(0x8004, GuestMemoryPermission::Write));
    uint8_t destination[8];
    std::memset(destination, 0xCC, sizeof(destination));
    assert(!memory.read(0x8000, destination, sizeof(destination)));
    for (uint8_t byte : destination) assert(byte == 0xCC);

    assert(memory.mappingCount() == 2 && memory.mappedBytes() == 8);
}

void testGuestAddressSpaceIsolationAndBoundarySafety() {
    using peanuts::cpu::GuestMemoryPermission;
    constexpr uint64_t sharedGuestVa = 0x400000;
    MappedGuestAddressSpace processA(8192);
    MappedGuestAddressSpace processB(8192);
    const uint8_t initialA[8] = {1,2,3,4,5,6,7,8};
    const uint8_t initialB[8] = {8,7,6,5,4,3,2,1};
    const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
    assert(processA.map(sharedGuestVa, sizeof(initialA), rw, initialA));
    assert(processB.map(sharedGuestVa, sizeof(initialB), rw, initialB));
    assert(processA.mappingCount() == 1 && processB.mappingCount() == 1);
    assert(processA.mappedBytes() == 8 && processB.mappedBytes() == 8);

    // Identical guest virtual addresses resolve to independent host backing.
    uint8_t readA[8]{}, readB[8]{};
    assert(processA.read(sharedGuestVa, readA, sizeof(readA)));
    assert(processB.read(sharedGuestVa, readB, sizeof(readB)));
    assert(std::memcmp(readA, initialA, sizeof(readA)) == 0);
    assert(std::memcmp(readB, initialB, sizeof(readB)) == 0);
    const uint8_t changed[4] = {0xaa,0xbb,0xcc,0xdd};
    assert(processA.write(sharedGuestVa + 2, changed, sizeof(changed)));
    assert(processA.read(sharedGuestVa, readA, sizeof(readA)));
    assert(processB.read(sharedGuestVa, readB, sizeof(readB)));
    assert(readA[2] == 0xaa && readA[5] == 0xdd);
    assert(std::memcmp(readB, initialB, sizeof(readB)) == 0);

    // Reads/writes cannot cross an unmapped end or wrap the address space.
    uint8_t boundary[2]{};
    assert(!processA.read(sharedGuestVa + 7, boundary, sizeof(boundary)));
    assert(!processA.write(sharedGuestVa + 7, changed, sizeof(boundary)));
    assert(!processA.read(UINT64_MAX - 1, boundary, sizeof(boundary)));
    assert(!processA.write(UINT64_MAX - 1, changed, sizeof(boundary)));

    // Permission changes are local to one address space and enforced.
    assert(processA.protect(sharedGuestVa, GuestMemoryPermission::Read));
    assert(!processA.write(sharedGuestVa, changed, 1));
    assert(processB.write(sharedGuestVa, changed, 1));
    assert(processB.read(sharedGuestVa, readB, 1) && readB[0] == 0xaa);
    assert(processA.read(sharedGuestVa, readA, 1) && readA[0] == 1);

    // Unmap and remap zero-initializes fresh backing; clear releases accounting.
    assert(processA.unmap(sharedGuestVa));
    assert(processA.mappingCount() == 0 && processA.mappedBytes() == 0);
    assert(!processA.read(sharedGuestVa, readA, 1));
    assert(processA.map(sharedGuestVa, 8, rw));
    assert(processA.read(sharedGuestVa, readA, sizeof(readA)));
    const uint8_t zeros[8]{};
    assert(std::memcmp(readA, zeros, sizeof(readA)) == 0);
    processA.clear();
    assert(processA.mappingCount() == 0 && processA.mappedBytes() == 0);
    assert(processB.mappingCount() == 1 && processB.mappedBytes() == 8);

    // A mapping larger than the budget is rejected without partial accounting.
    MappedGuestAddressSpace constrained(16);
    assert(constrained.map(0x800000, 16, rw));
    assert(!constrained.map(0x900000, 1, rw));
    assert(constrained.mappingCount() == 1 && constrained.mappedBytes() == 16);
}


void testExecutorIntegratedSvcDispatch() {
    using peanuts::runtime::GuestProcessExecutor;
    using peanuts::runtime::GuestProcessSyncRuntime;
    using peanuts::runtime::GuestProcessHandleTable;
    using peanuts::runtime::GuestThreadSyncObject;
    using Session = peanuts::runtime::GuestProcessSession;
    const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
    std::array<uint8_t, 12> code{};
    put32(code, 0, 0xd2800540); // MOVZ X0, #42
    put32(code, 4, 0xd4000001); // SVC #0: test-only verified handler
    put32(code, 8, 0xd4000021); // SVC #1: test-only thread exit
    auto memory = std::make_unique<MappedGuestAddressSpace>(8192);
    assert(memory->map(0xA000, code.size(), rx, code.data()));

    GuestProcessExecutor process;
    assert(process.create(std::move(memory)));
    assert(process.beginLoading() && process.finishLoading());
    auto initial = initialState(0xA000);
    assert(process.addThread(1, initial));
    assert(process.registerSvcHandler(0, "unit-test fixture only: controlled register transform",
        [](GuestSvcContext& context) {
            context.x[0] += 1;
            return GuestSvcDisposition::Handled;
        }));
    assert(process.registerSvcHandler(1, "unit-test fixture only: cooperative thread exit",
        [](GuestSvcContext&) { return GuestSvcDisposition::ThreadExit; }));

    auto exit = process.runSlice(1, 100);
    assert(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0);
    // The executor must not skip the SVC handoff and continue at the next
    // guest instruction until the service boundary has been handled.
    const auto skippedSvc = process.runSlice(1, 100);
    assert(skippedSvc.kind == ExitKind::InvalidRequest);
    Session::ThreadRecord pendingSvcRecord{};
    assert(process.thread(1, pendingSvcRecord));
    assert(pendingSvcRecord.state == Session::ThreadState::Ready);
    assert(pendingSvcRecord.lastExit.kind == ExitKind::SupervisorCall);
    assert(pendingSvcRecord.lastExit.svcNumber == 0);
    assert(pendingSvcRecord.context.pc == exit.guestPc);
    auto result = process.dispatchSvc(1, exit);
    assert(result.disposition == GuestSvcDisposition::Handled);
    Session::ThreadRecord record{};
    assert(process.thread(1, record));
    assert(record.context.x[0] == 43);
    assert(record.state == Session::ThreadState::Ready);
    assert(process.dispatchSvc(1, exit).disposition == GuestSvcDisposition::Invalid);

    exit = process.runSlice(1, 100);
    assert(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 1);
    result = process.dispatchSvc(1, exit);
    assert(result.disposition == GuestSvcDisposition::ThreadExit);
    assert(process.thread(1, record));
    assert(record.state == Session::ThreadState::Exited);
    assert(process.liveThreadCount() == 0);
    assert(process.state() == Session::State::Ready);
    assert(process.requestStop() && process.state() == Session::State::Stopped);
    process.reset();

    // Verified ExitProcess SVC #0x07 stops every quiescent guest thread and
    // releases every JIT/processor slot; it is distinct from ExitThread.
    std::array<uint8_t, 4> processExitCode{};
    put32(processExitCode, 0, 0xd40000e1); // SVC #0x07: ExitProcess
    auto processExitMemory = std::make_unique<MappedGuestAddressSpace>(8192);
    assert(processExitMemory->map(0xC000, processExitCode.size(), rx, processExitCode.data()));
    GuestProcessExecutor processExitProcess;
    assert(processExitProcess.create(std::move(processExitMemory)));
    assert(processExitProcess.beginLoading() && processExitProcess.finishLoading());
    assert(processExitProcess.addThread(17, initialState(0xC000)));
    assert(processExitProcess.addThread(18, initialState(0xC000)));
    GuestProcessSyncRuntime::Handle processExitHandle = 0, processSiblingHandle = 0;
    assert(processExitProcess.guestThreadHandle(17, processExitHandle));
    assert(processExitProcess.guestThreadHandle(18, processSiblingHandle));
    GuestProcessSyncRuntime::Handle processExitEvent = 0;
    assert(processExitProcess.withSyncRuntime([&](auto& runtime) { return runtime.createEvent(processExitEvent); }));
    assert(processExitProcess.withSyncRuntime([&](auto& runtime) { return runtime.waitSynchronization(
        18, {processExitHandle}, 0x1008, -1); }).disposition ==
        GuestProcessSyncRuntime::WaitDisposition::Blocked);
    assert(processExitProcess.withSyncRuntime([&](auto& runtime) { return runtime.pendingWaitCount(); }) == 1);
    assert(processExitProcess.hasExclusiveMonitor());
    exit = processExitProcess.runSlice(17, 100);
    assert(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0x07);
    result = processExitProcess.dispatchSvc(17, exit);
    assert(result.disposition == GuestSvcDisposition::ProcessExit);
    assert(processExitProcess.state() == Session::State::Stopped);
    assert(processExitProcess.liveThreadCount() == 0);
    assert(processExitProcess.activeAdapterCount() == 0);
    assert(processExitProcess.activeProcessorSlotCount() == 0);
    assert(processExitProcess.pendingSvcDispatchGuardCount() == 0);
    assert(!processExitProcess.hasExclusiveMonitor());
    assert(processExitProcess.withSyncRuntime([&](auto& runtime) { return runtime.pendingWaitCount(); }) == 0);
    assert(processExitProcess.withSyncRuntime([&](auto& runtime) { return runtime.queuedCompletionCount(); }) == 0);
    for (const auto handle : {processExitHandle, processSiblingHandle}) {
        std::shared_ptr<GuestThreadSyncObject> object;
        assert(processExitProcess.withSyncRuntime([&](auto& runtime) { return runtime.handleTable().getThread(handle, object); }) ==
               GuestProcessHandleTable::Result::Success);
        assert(object->isSignaled());
    }
    const auto waitAfterExit = processExitProcess.withSyncRuntime([&](auto& runtime) { return runtime.waitSynchronization(
        18, {processExitEvent}, 0x100C, -1); });
    assert(waitAfterExit.disposition == GuestProcessSyncRuntime::WaitDisposition::InvalidState);
    Session::ThreadRecord exitingRecord{}, siblingRecord{};
    assert(processExitProcess.thread(17, exitingRecord));
    assert(processExitProcess.thread(18, siblingRecord));
    assert(exitingRecord.state == Session::ThreadState::Exited);
    assert(siblingRecord.state == Session::ThreadState::Exited);
    assert(processExitProcess.dispatchSvc(17, exit).disposition == GuestSvcDisposition::Invalid);
    assert(processExitProcess.runSlice(18, 100).kind == ExitKind::InvalidRequest);
    assert(processExitProcess.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(processExitHandle); }));
    assert(processExitProcess.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(processSiblingHandle); }));
    assert(processExitProcess.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(processExitEvent); }));
    assert(processExitProcess.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) == 0);
    processExitProcess.reset();
    assert(!processExitProcess.hasExclusiveMonitor());

    // No guessed/default service: an unregistered SVC remains terminal and
    // observable rather than being mistaken for ExitProcess or another call.
    std::array<uint8_t, 4> unknownCode{};
    put32(unknownCode, 0, 0xd4000001u | (0x1234u << 5u)); // SVC #0x1234
    auto unknownMemory = std::make_unique<MappedGuestAddressSpace>(8192);
    assert(unknownMemory->map(0xB000, unknownCode.size(), rx, unknownCode.data()));
    GuestProcessExecutor unknownProcess;
    assert(unknownProcess.create(std::move(unknownMemory)));
    assert(unknownProcess.beginLoading() && unknownProcess.finishLoading());
    auto unknownInitial = initialState(0xB000);
    assert(unknownProcess.addThread(7, unknownInitial));
    exit = unknownProcess.runSlice(7, 100);
    assert(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0x1234);
    result = unknownProcess.dispatchSvc(7, exit);
    assert(result.disposition == GuestSvcDisposition::Unsupported);
    assert(unknownProcess.state() == Session::State::Faulted);
    assert(unknownProcess.thread(7, record));
    assert(record.state == Session::ThreadState::Faulted);
    assert(record.lastExit.kind == ExitKind::UnsupportedSupervisorCall);
    assert(record.lastExit.svcNumber == 0x1234);
    unknownProcess.reset();
}



void testGuestThreadCreateStartSvcValidationOrderAndAtomicity() {
    using peanuts::runtime::GuestProcessExecutor;
    using peanuts::runtime::GuestThreadSvcAbi;
    using peanuts::runtime::GuestProcessSyncRuntime;
    using peanuts::runtime::GuestProcessSession;
    using Result = GuestThreadSvcAbi::Result;
    using GuestSvcDisposition = peanuts::cpu::GuestSvcDisposition;

    const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
    const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;

    const auto runCase = [&](uint16_t outputAddress, uint16_t priority,
                             int32_t coreId, Result expectedResult,
                             bool expectCreated, bool fillCapacity = false) {
        std::array<uint8_t, 40> parentCode{};
        const auto movzX = [](uint8_t rd, uint16_t immediate) {
            return 0xD2800000u |
                   (static_cast<uint32_t>(immediate) << 5u) | rd;
        };
        const auto movzW = [](uint8_t rd, uint16_t immediate) {
            return 0x52800000u |
                   (static_cast<uint32_t>(immediate) << 5u) | rd;
        };

        put32(parentCode, 0, movzX(0, outputAddress)); // out handle*
        put32(parentCode, 4, movzX(1, 0x2000));       // entry point
        put32(parentCode, 8, movzX(2, 0x1234));        // argument
        put32(parentCode, 12, movzX(3, 0x5000));      // user stack top
        put32(parentCode, 16, movzW(4, priority));    // priority
        if (coreId == GuestThreadSvcAbi::IdealCoreUseProcessValue) {
            put32(parentCode, 20, 0x12800025u);        // MOVN W5, #1 -> -2
        } else {
            put32(parentCode, 20, movzW(5, static_cast<uint16_t>(coreId)));
        }
        put32(parentCode, 24, movzX(6, outputAddress)); // preserve out ptr
        put32(parentCode, 28, 0xD4000101u);             // SVC #8 CreateThread
        put32(parentCode, 32, 0xB94000C0u);             // LDR W0, [X6]
        put32(parentCode, 36, 0xD4000121u);             // SVC #9 StartThread

        std::array<uint8_t, 4> childCode{};
        put32(childCode, 0, 0xD503201Fu); // NOP (valid A64 entry instruction)

        auto memory = std::make_unique<MappedGuestAddressSpace>(0x40000);
        assert(memory->map(0x1000, parentCode.size(), rx, parentCode.data()));
        assert(memory->map(0x2000, childCode.size(), rx, childCode.data()));
        if (outputAddress == 0x3000)
            assert(memory->map(0x3000, sizeof(uint32_t), rw));
        assert(memory->map(0x4000, 0x1000, rw));

        GuestProcessExecutor process;
        assert(process.create(std::move(memory)));
        assert(process.beginLoading() && process.finishLoading());
        assert(process.addThread(1, initialState(0x1000)));
        if (fillCapacity) {
            for (uint64_t id = 2; id <= 64; ++id)
                assert(process.addThread(id, initialState(0x2000)));
            assert(!process.hasGuestThreadCapacity());
        }
        const size_t baselineThreads = fillCapacity ? 64u : 1u;
        assert(process.threadCount() == baselineThreads);
        assert(process.activeAdapterCount() == baselineThreads);
        assert(process.activeProcessorSlotCount() == baselineThreads);
        assert(process.threadLocalRegionCount() == baselineThreads);
        assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) == baselineThreads);

        const auto createExit = process.runSlice(1, 100);
        assert(createExit.kind == ExitKind::SupervisorCall);
        assert(createExit.svcNumber == 8);
        const auto createResult = process.dispatchSvc(1, createExit);
        assert(createResult.disposition == GuestSvcDisposition::Handled);

        GuestProcessExecutor::ThreadRecord parent{};
        assert(process.thread(1, parent));
        assert(parent.context.x[0] == static_cast<uint32_t>(expectedResult));

        if (!expectCreated) {
            // A rejected CreateThread request must not publish any child,
            // handle, processor slot, adapter, or TLS region.
            assert(process.threadCount() == baselineThreads);
            assert(process.activeAdapterCount() == baselineThreads);
            assert(process.activeProcessorSlotCount() == baselineThreads);
            assert(process.threadLocalRegionCount() == baselineThreads);
            assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) == baselineThreads);
            return;
        }

        assert(expectedResult == Result::Success);
        std::array<uint8_t, sizeof(uint32_t)> handleBytes{};
        assert(process.addressSpaceUnsafe()->read(
            outputAddress, handleBytes.data(), handleBytes.size()));
        const uint32_t childHandle =
            static_cast<uint32_t>(handleBytes[0]) |
            (static_cast<uint32_t>(handleBytes[1]) << 8u) |
            (static_cast<uint32_t>(handleBytes[2]) << 16u) |
            (static_cast<uint32_t>(handleBytes[3]) << 24u);
        assert(childHandle != 0);
        assert(process.threadCount() == 2);
        assert(process.activeAdapterCount() == 2);
        assert(process.activeProcessorSlotCount() == 2);
        assert(process.threadLocalRegionCount() == 2);
        assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) == 2);

        GuestProcessExecutor::ThreadRecord child{};
        assert(process.thread(2, child));
        assert(child.state == GuestProcessSession::ThreadState::Initialized);
        assert(child.priority == 30);
        assert(child.idealCoreId == 0); // Host policy for process-ideal core.

        // Exercise the guest StartThread SVC using the handle actually written
        // by CreateThread, rather than calling the executor helper directly.
        const auto startExit = process.runSlice(1, 100);
        assert(startExit.kind == ExitKind::SupervisorCall);
        assert(startExit.svcNumber == 9);
        assert(process.dispatchSvc(1, startExit).disposition ==
               GuestSvcDisposition::Handled);
        assert(process.thread(2, child));
        assert(child.state == GuestProcessSession::ThreadState::Ready);
        assert(child.context.pc == 0x2000);

        assert(process.requestStop());
        assert(process.threadLocalRegionCount() == 0);
        assert(process.activeAdapterCount() == 0);
        assert(process.activeProcessorSlotCount() == 0);
    };

    // Atmosphere checks core validity before priority and only then reaches
    // output-handle handling. This combination previously returned
    // InvalidPointer first in the Android handler.
    runCase(0x9000, 64, 99, Result::InvalidCoreId, false);
    runCase(0x9000, 64, 0, Result::InvalidPriority, false);
    runCase(0x9000, 30, 0, Result::InvalidPointer, false);
    // Resource reservation precedes final handle publication in Atmosphere;
    // a full thread pool therefore wins over an invalid output address.
    runCase(0x9000, 30, 0, Result::LimitReached, false, true);
    runCase(0x3000, 30, GuestThreadSvcAbi::IdealCoreUseProcessValue,
            Result::Success, true);
    // Simulate a hostile/racing address-space failure: validateWrite succeeds,
    // but the actual output-handle write fails after the child is allocated.
    class FailingOutputAddressSpace final : public peanuts::cpu::GuestAddressSpace {
    public:
        bool map(uint64_t address, size_t size, GuestMemoryPermission permissions,
                 const uint8_t* initialData = nullptr) {
            return backing_.map(address, size, permissions, initialData);
        }
        void failWriteAt(uint64_t address) {
            failAddress_ = address;
            failNext_ = true;
        }
        bool read(uint64_t address, uint8_t* destination, size_t size) override {
            return backing_.read(address, destination, size);
        }
        bool write(uint64_t address, const uint8_t* source, size_t size) override {
            if (failNext_ && address == failAddress_) {
                failNext_ = false;
                return false;
            }
            return backing_.write(address, source, size);
        }
        bool validateWrite(uint64_t address, size_t size) const override {
            return backing_.validateWrite(address, size);
        }
        peanuts::cpu::GuestCompareWriteResult compareWrite(
            uint64_t address, const uint8_t* expected,
            const uint8_t* desired, size_t size) override {
            return backing_.compareWrite(address, expected, desired, size);
        }
        bool fetchCode(uint64_t address, uint32_t& instruction) override {
            return backing_.fetchCode(address, instruction);
        }
    private:
        bool allocateThreadLocalRegion(uint64_t& address) override {
            return backing_.allocateThreadLocalRegion(address);
        }
        bool releaseThreadLocalRegion(uint64_t address) override {
            return backing_.releaseThreadLocalRegion(address);
        }
        MappedGuestAddressSpace backing_{0x40000};
        uint64_t failAddress_ = 0;
        bool failNext_ = false;
    };

    std::array<uint8_t, 40> parentCode{};
    const auto movzX = [](uint8_t rd, uint16_t immediate) {
        return 0xD2800000u |
               (static_cast<uint32_t>(immediate) << 5u) | rd;
    };
    const auto movzW = [](uint8_t rd, uint16_t immediate) {
        return 0x52800000u |
               (static_cast<uint32_t>(immediate) << 5u) | rd;
    };
    put32(parentCode, 0, movzX(0, 0x3000));
    put32(parentCode, 4, movzX(1, 0x2000));
    put32(parentCode, 8, movzX(2, 0x1234));
    put32(parentCode, 12, movzX(3, 0x5000));
    put32(parentCode, 16, movzW(4, 30));
    put32(parentCode, 20, 0x12800025u); // MOVN W5, #1 -> process-ideal core
    put32(parentCode, 24, movzX(6, 0x3000));
    put32(parentCode, 28, 0xD4000101u); // SVC #8 CreateThread
    put32(parentCode, 32, 0xB94000C0u);
    put32(parentCode, 36, 0xD4000121u);

    std::array<uint8_t, 4> childCode{};
    put32(childCode, 0, 0xD503201Fu);
    const uint32_t sentinel = 0xA1B2C3D4u;
    const std::array<uint8_t, sizeof(sentinel)> sentinelBytes{{
        static_cast<uint8_t>(sentinel),
        static_cast<uint8_t>(sentinel >> 8u),
        static_cast<uint8_t>(sentinel >> 16u),
        static_cast<uint8_t>(sentinel >> 24u)
    }};
    auto failingMemory = std::make_unique<FailingOutputAddressSpace>();
    auto* failingMemoryView = failingMemory.get();
    assert(failingMemory->map(0x1000, parentCode.size(), rx, parentCode.data()));
    assert(failingMemory->map(0x2000, childCode.size(), rx, childCode.data()));
    assert(failingMemory->map(0x3000, sentinelBytes.size(), rw, sentinelBytes.data()));
    assert(failingMemory->map(0x4000, 0x1000, rw));
    assert(failingMemory->validateWrite(0x3000, sizeof(uint32_t)));
    failingMemory->failWriteAt(0x3000);

    GuestProcessExecutor failingProcess;
    assert(failingProcess.create(std::move(failingMemory)));
    assert(failingProcess.beginLoading() && failingProcess.finishLoading());
    assert(failingProcess.addThread(1, initialState(0x1000)));
    const auto failingExit = failingProcess.runSlice(1, 100);
    assert(failingExit.kind == ExitKind::SupervisorCall &&
           failingExit.svcNumber == 8);
    assert(failingProcess.dispatchSvc(1, failingExit).disposition ==
           GuestSvcDisposition::Handled);

    GuestProcessExecutor::ThreadRecord failingParent{};
    assert(failingProcess.thread(1, failingParent));
    assert(failingParent.context.x[0] ==
           static_cast<uint32_t>(Result::InvalidPointer));
    assert(failingProcess.threadCount() == 1);
    assert(failingProcess.activeAdapterCount() == 1);
    assert(failingProcess.activeProcessorSlotCount() == 1);
    assert(failingProcess.threadLocalRegionCount() == 1);
    assert(failingProcess.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) == 1);
    assert(!failingProcess.thread(2, failingParent));

    std::array<uint8_t, sizeof(uint32_t)> unchangedBytes{};
    assert(failingMemoryView->read(
        0x3000, unchangedBytes.data(), unchangedBytes.size()));
    assert(unchangedBytes == sentinelBytes);
    assert(failingProcess.requestStop());
    assert(failingProcess.threadLocalRegionCount() == 0);
}

void testExecutorGuestThreadCoreAffinityPolicy() {
    using peanuts::runtime::GuestProcessExecutor;
    using peanuts::runtime::GuestThreadSvcAbi;

    GuestProcessExecutor process;
    auto memory = std::make_unique<MappedGuestAddressSpace>(4096);
    assert(process.create(std::move(memory)));

    // A process limited to virtual core 2 must resolve the -2 sentinel to
    // core 2 and must reject explicit cores not present in its mask.
    assert(process.configureGuestThreadCoreAffinity(0b0100u, 2));
    assert(!process.configureGuestThreadCoreAffinity(0b0001u, 2));
    int32_t resolvedCore = -1;
    const uint32_t processIdealCore = static_cast<uint32_t>(
        GuestThreadSvcAbi::IdealCoreUseProcessValue);
    assert(process.resolveGuestThreadCoreId(processIdealCore, resolvedCore));
    assert(resolvedCore == 2);
    assert(process.resolveGuestThreadCoreId(2, resolvedCore));
    assert(resolvedCore == 2);
    assert(!process.resolveGuestThreadCoreId(0, resolvedCore));
    assert(!process.resolveGuestThreadCoreId(4, resolvedCore));

    assert(process.beginLoading());
    assert(process.configureGuestThreadCoreAffinity(0b1000u, 3));
    assert(process.resolveGuestThreadCoreId(processIdealCore, resolvedCore));
    assert(resolvedCore == 3);
    assert(process.finishLoading());

    // Policy changes are closed once thread creation/execution becomes Ready.
    assert(!process.configureGuestThreadCoreAffinity(0x0Fu, 0));
    A64ThreadState initial{};
    initial.pc = 0x1000;
    assert(process.addThread(1, initial));
    assert(!process.configureGuestThreadCoreAffinity(0b0001u, 0));
    assert(!process.resolveGuestThreadCoreId(2, resolvedCore));

    // Reset must not leak affinity metadata into the next process.
    process.reset();
    assert(process.resolveGuestThreadCoreId(processIdealCore, resolvedCore));
    assert(resolvedCore == 0);
    for (uint32_t core = 0; core < GuestThreadSvcAbi::VirtualCoreCount; ++core) {
        assert(process.resolveGuestThreadCoreId(core, resolvedCore));
        assert(resolvedCore == static_cast<int32_t>(core));
    }
    assert(!process.resolveGuestThreadCoreId(4, resolvedCore));
}

void testExecutorAppliesParsedNpdmThreadProfile() {
    using peanuts::runtime::GuestProcessExecutor;
    using peanuts::runtime::GuestThreadSvcAbi;
    using peanuts::runtime::GuestNpdmThreadAffinity;

    constexpr uint32_t acidOffset = 0x80;
    constexpr uint32_t acidSize = 0x244;
    constexpr uint32_t aciOffset = acidOffset + acidSize;
    constexpr uint32_t aciSize = 0x44;
    std::vector<uint8_t> npdm(aciOffset + aciSize, 0);
    const auto put32Npdm = [&](size_t offset, uint32_t value) {
        assert(offset + 4 <= npdm.size());
        for (size_t i = 0; i < 4; ++i)
            npdm[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
    };
    const auto kernelFlags = [](uint32_t minPriority, uint32_t maxPriority,
                                uint32_t minCore, uint32_t maxCore) {
        return 0x7u | (maxPriority << 4u) | (minPriority << 10u) |
               (minCore << 16u) | (maxCore << 24u);
    };

    put32Npdm(0, 0x4154454Du); // META
    npdm[0x0E] = 20; // main_thread_priority
    npdm[0x0F] = 2;  // default_cpu_id
    put32Npdm(0x70, aciOffset);
    put32Npdm(0x74, aciSize);
    put32Npdm(0x78, acidOffset);
    put32Npdm(0x7C, acidSize);
    put32Npdm(acidOffset + 0x200, 0x44494341u); // ACID
    put32Npdm(acidOffset + 0x230, 0x240);
    put32Npdm(acidOffset + 0x234, 4);
    put32Npdm(acidOffset + 0x240, kernelFlags(4, 63, 0, 3));
    put32Npdm(aciOffset, 0x30494341u); // ACI0
    put32Npdm(aciOffset + 0x30, 0x40);
    put32Npdm(aciOffset + 0x34, 4);
    put32Npdm(aciOffset + 0x40, kernelFlags(10, 30, 1, 2));

    GuestNpdmThreadAffinity profile{};
    std::string error;
    assert(peanuts::runtime::parseGuestNpdmThreadAffinity(
        npdm.data(), npdm.size(), profile, &error));
    assert(error.empty());
    assert(profile.coreMask == 0b0110u);
    assert(profile.idealCoreId == 2);
    assert(profile.minimumThreadPriority == 10);
    assert(profile.maximumThreadPriority == 30);
    assert(profile.mainThreadPriority == 20);

    GuestProcessExecutor process;
    auto memory = std::make_unique<MappedGuestAddressSpace>(4096);
    assert(process.create(std::move(memory)));
    assert(process.configureGuestThreadProfile(profile));
    int32_t resolvedCore = -1;
    const uint32_t processIdealCore = static_cast<uint32_t>(
        GuestThreadSvcAbi::IdealCoreUseProcessValue);
    assert(process.resolveGuestThreadCoreId(processIdealCore, resolvedCore));
    assert(resolvedCore == 2);
    assert(!process.resolveGuestThreadCoreId(0, resolvedCore));
    assert(process.resolveGuestThreadCoreId(1, resolvedCore));
    assert(resolvedCore == 1);
    assert(process.isGuestThreadPriorityAllowed(10));
    assert(process.isGuestThreadPriorityAllowed(20));
    assert(process.isGuestThreadPriorityAllowed(30));
    assert(!process.isGuestThreadPriorityAllowed(9));
    assert(!process.isGuestThreadPriorityAllowed(31));

    assert(process.beginLoading());
    auto invalidProfile = profile;
    invalidProfile.mainThreadPriority = 31;
    assert(!process.configureGuestThreadProfile(invalidProfile));
    assert(process.finishLoading());
    A64ThreadState initial{};
    initial.pc = 0x1000;
    assert(process.addThread(1, initial));
    GuestProcessExecutor::ThreadRecord initialThread{};
    assert(process.thread(1, initialThread));
    assert(initialThread.priority == 20 && initialThread.idealCoreId == 2);
    assert(!process.configureGuestThreadProfile(profile));

    // Internal callers cannot bypass the process priority capability by
    // skipping the guest SVC handler's earlier validation.
    uint64_t deniedThreadId = UINT64_MAX;
    peanuts::runtime::GuestProcessSyncRuntime::Handle deniedHandle = UINT32_MAX;
    const size_t threadsBeforeDeniedCreate = process.threadCount();
    const size_t tlsBeforeDeniedCreate = process.threadLocalRegionCount();
    assert(process.createGuestThread(1, 0x1000, 0, 0x2000, 9, 2,
        deniedThreadId, deniedHandle) ==
        GuestThreadSvcAbi::CreateResult::InvalidPriority);
    assert(deniedThreadId == 0 && deniedHandle == 0);
    assert(process.threadCount() == threadsBeforeDeniedCreate);
    assert(process.threadLocalRegionCount() == tlsBeforeDeniedCreate);

    deniedThreadId = UINT64_MAX;
    deniedHandle = UINT32_MAX;
    assert(process.createGuestThread(1, 0x1000, 0, 0x2000, 20, 0,
        deniedThreadId, deniedHandle) ==
        GuestThreadSvcAbi::CreateResult::InvalidCoreId);
    assert(deniedThreadId == 0 && deniedHandle == 0);
    assert(process.threadCount() == threadsBeforeDeniedCreate);
    assert(process.threadLocalRegionCount() == tlsBeforeDeniedCreate);
    process.reset();

    // A malformed NPDM cannot be applied as an executor policy.
    npdm[0] = 0;
    GuestNpdmThreadAffinity malformed{};
    assert(!peanuts::runtime::parseGuestNpdmThreadAffinity(
        npdm.data(), npdm.size(), malformed, &error));
    assert(!process.configureGuestThreadProfile(malformed));
}

void testExecutorCreateThreadResourceBoundaries() {
    using peanuts::runtime::GuestProcessExecutor;
    using peanuts::runtime::GuestProcessHandleTable;
    using CreateResult = peanuts::runtime::GuestThreadSvcAbi::CreateResult;
    using Handle = peanuts::runtime::GuestProcessSyncRuntime::Handle;

    const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
    const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
    const std::array<uint8_t, 4> nop{{0x1F, 0x20, 0x03, 0xD5}};
    auto memory = std::make_unique<MappedGuestAddressSpace>(0x40000);
    auto* mappedMemory = memory.get();
    assert(memory->map(0x1000, nop.size(), rx, nop.data()));
    assert(memory->map(0x2000, 0x1000, rw));

    GuestProcessExecutor process;
    assert(process.create(std::move(memory)));
    assert(process.beginLoading() && process.finishLoading());
    auto parent = initialState(0x1000);
    parent.sp = 0x3000;
    parent.fpcr = 0x01000000;
    parent.fpsr = 0x00000001;
    assert(process.addThread(100, parent));
    GuestProcessExecutor::ThreadRecord parentRecord{};
    assert(process.thread(100, parentRecord));
    assert(parentRecord.context.tpidrroEl0 != 0);
    assert(process.threadLocalRegionCount() == 1);
    peanuts::runtime::GuestProcessSyncRuntime::Handle parentHandle = 0;
    assert(process.guestThreadHandle(100, parentHandle));
    std::array<uint8_t, sizeof(uint32_t)> parentHandleBytes{};
    assert(process.addressSpaceUnsafe()->read(
        parentRecord.context.tpidrroEl0 +
            peanuts::cpu::GuestThreadLocalRegionLayout::ThreadHandleOffset,
        parentHandleBytes.data(), parentHandleBytes.size()));
    const uint32_t storedParentHandle =
        static_cast<uint32_t>(parentHandleBytes[0]) |
        (static_cast<uint32_t>(parentHandleBytes[1]) << 8u) |
        (static_cast<uint32_t>(parentHandleBytes[2]) << 16u) |
        (static_cast<uint32_t>(parentHandleBytes[3]) << 24u);
    assert(storedParentHandle == parentHandle);

    struct Child {
        uint64_t id;
        Handle handle;
    };
    std::vector<Child> children;
    children.reserve(63);
    for (uint64_t i = 0; i < 63; ++i) {
        uint64_t childId = UINT64_MAX;
        Handle childHandle = UINT32_MAX;
        const auto result = process.createGuestThread(
            100, 0x1000, 0xABC000u + i, 0x3000u, 30, 3,
            childId, childHandle);
        assert(result == CreateResult::Created);
        assert(childId != 0 && childHandle != 0);
        GuestProcessExecutor::ThreadRecord child{};
        assert(process.thread(childId, child));
        assert(child.state == GuestProcessExecutor::Session::ThreadState::Initialized);
        assert(child.context.pc == 0x1000);
        assert(child.context.sp == 0x3000);
        assert(child.context.x[0] == 0xABC000u + i);
        assert(child.context.x[1] == 0 && child.context.x[2] == 0 &&
               child.context.x[30] == 0);
        assert(child.context.pstate == 0 && child.context.tpidrEl0 == 0);
        assert(child.context.tpidrroEl0 != 0 &&
               child.context.tpidrroEl0 % peanuts::cpu::GuestThreadLocalRegionLayout::Size == 0);
        assert(child.context.tpidrroEl0 != parentRecord.context.tpidrroEl0);
        assert(child.context.fpcr == parent.fpcr && child.context.fpsr == parent.fpsr);
        assert(child.priority == 30 && child.idealCoreId == 3);
        std::array<uint8_t, sizeof(uint32_t)> tlsHandleBytes{};
        assert(process.addressSpaceUnsafe()->read(
            child.context.tpidrroEl0 +
                peanuts::cpu::GuestThreadLocalRegionLayout::ThreadHandleOffset,
            tlsHandleBytes.data(), tlsHandleBytes.size()));
        const uint32_t tlsHandle =
            static_cast<uint32_t>(tlsHandleBytes[0]) |
            (static_cast<uint32_t>(tlsHandleBytes[1]) << 8u) |
            (static_cast<uint32_t>(tlsHandleBytes[2]) << 16u) |
            (static_cast<uint32_t>(tlsHandleBytes[3]) << 24u);
        assert(tlsHandle == childHandle);
        children.push_back({childId, childHandle});
    }

    assert(process.threadCount() == 64);
    assert(process.activeAdapterCount() == 64);
    assert(process.activeProcessorSlotCount() == 64);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) == 64);
    assert(process.threadLocalRegionCount() == 64);
    assert(!process.hasGuestThreadCapacity());

    uint64_t overflowId = UINT64_MAX;
    Handle overflowHandle = UINT32_MAX;
    assert(process.createGuestThread(100, 0x1000, 0, 0x3000, 10, 0,
        overflowId, overflowHandle) == CreateResult::LimitReached);
    assert(overflowId == 0 && overflowHandle == 0);
    assert(process.createGuestThread(0xDEAD, 0x1000, 0, 0x3000, 10, 0,
        overflowId, overflowHandle) == CreateResult::InvalidState);
    assert(overflowId == 0 && overflowHandle == 0);

    for (const auto& child : children)
        assert(process.discardUnstartedGuestThread(child.id, child.handle));
    assert(process.threadCount() == 1);
    assert(process.activeAdapterCount() == 1);
    assert(process.activeProcessorSlotCount() == 1);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) == 1);
    assert(process.threadLocalRegionCount() == 1);
    assert(process.hasGuestThreadCapacity());

    std::vector<Handle> events;
    while (process.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) < GuestProcessHandleTable::MaxTableSize) {
        Handle event = 0;
        assert(process.withSyncRuntime([&](auto& runtime) { return runtime.createEvent(event); }));
        events.push_back(event);
    }
    overflowId = UINT64_MAX;
    overflowHandle = UINT32_MAX;
    assert(process.createGuestThread(100, 0x1000, 0, 0x3000, 10, 0,
        overflowId, overflowHandle) == CreateResult::OutOfHandles);
    assert(overflowId == 0 && overflowHandle == 0);
    assert(process.threadCount() == 1);
    assert(process.activeAdapterCount() == 1);
    assert(process.activeProcessorSlotCount() == 1);
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) == GuestProcessHandleTable::MaxTableSize);

    for (Handle event : events) assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(event); }));
    assert(process.requestStop());
    assert(process.threadLocalRegionCount() == 0);
    assert(process.activeAdapterCount() == 0);
    assert(process.activeProcessorSlotCount() == 0);
    assert(mappedMemory->mappedBytes() == nop.size() + 0x1000);
    Handle currentParentHandle = 0;
    assert(process.guestThreadHandle(100, currentParentHandle));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(currentParentHandle); }));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) == 0);
    process.reset();
}


void testGuestThreadStartupTpidrroAndThreadHandle() {
    using peanuts::runtime::GuestProcessExecutor;
    using CreateResult = peanuts::runtime::GuestThreadSvcAbi::CreateResult;
    using Handle = peanuts::runtime::GuestProcessSyncRuntime::Handle;
    const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
    const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
    std::array<uint8_t, 16> code{};
    put32(code, 0, 0xD53BD061); // MRS X1, TPIDRRO_EL0
    put32(code, 4, 0xB9411022); // LDR W2, [X1, #0x110] (ThreadLocalRegion.thread_handle)
    put32(code, 8, 0xAA0203E0); // MOV X0, X2
    put32(code, 12, 0xD4000001); // SVC #0

    auto memory = std::make_unique<MappedGuestAddressSpace>(0x40000);
    assert(memory->map(0x1000, code.size(), rx, code.data()));
    assert(memory->map(0x2000, 0x1000, rw));
    GuestProcessExecutor process;
    assert(process.create(std::move(memory)));
    assert(process.beginLoading() && process.finishLoading());
    auto parent = initialState(0x1000);
    parent.sp = 0x3000;
    assert(process.addThread(1, parent));

    uint64_t childId = 0;
    Handle childHandle = 0;
    // Deliberately pass an instruction-set marker bit and misaligned SP.
    // Atmosphere clears PC bit zero and aligns the user stack down to 16 bytes.
    assert(process.createGuestThread(1, 0x1001, 0xFEEDBEEFu, 0x300F,
        24, 2, childId, childHandle) == CreateResult::Created);
    GuestProcessExecutor::ThreadRecord created{};
    assert(process.thread(childId, created));
    assert(created.state == GuestProcessExecutor::Session::ThreadState::Initialized);
    assert(created.context.pc == 0x1000);
    assert(created.context.sp == 0x3000);
    assert(created.context.x[0] == 0xFEEDBEEFu);
    assert(created.context.tpidrroEl0 != 0);
    assert(created.context.tpidrEl0 == 0);
    assert(process.startGuestThread(childHandle) ==
           GuestProcessExecutor::GuestThreadStartResult::Started);

    const auto exit = process.runSlice(childId, 100);
    assert(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0);
    GuestProcessExecutor::ThreadRecord after{};
    assert(process.thread(childId, after));
    assert(after.context.x[0] == childHandle);
    assert(after.context.tpidrroEl0 == created.context.tpidrroEl0);
    assert(process.threadLocalRegionCount() == 2);
    process.reset();
    assert(process.threadLocalRegionCount() == 0);
}

void testA64BarrierInstructionsAndIsbDispatch() {
    constexpr uint64_t codeBase = 0xD000;
    constexpr uint64_t dataBase = 0xE000;
    constexpr uint64_t expected = 0xA57B4A771Eull;
    const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
    const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;

    std::array<uint8_t, 24> code{};
    put32(code, 0, 0xF9000024);  // STR X4, [X1]
    put32(code, 4, 0xD5033BBF);  // DMB ISH
    put32(code, 8, 0xF9400022);  // LDR X2, [X1]
    put32(code, 12, 0xD5033F9F); // DSB SY
    put32(code, 16, 0xD5033FDF); // ISB
    put32(code, 20, 0xD4000001); // SVC #0

    MappedGuestAddressSpace memory(4096);
    std::array<uint8_t, 8> initial{};
    assert(memory.map(codeBase, code.size(), rx, code.data()));
    assert(memory.map(dataBase, initial.size(), rw, initial.data()));

    DynarmicA64Adapter adapter(memory);
    assert(adapter.valid());
    auto state = initialState(codeBase);
    state.x[1] = dataBase;
    state.x[4] = expected;
    assert(adapter.restoreThread(state));

    const auto exit = adapter.runSlice(1000);
    assert(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0);
    A64ThreadState saved{};
    assert(adapter.saveThread(saved));
    assert(saved.x[2] == expected);
    assert(adapter.instructionSynchronizationBarrierCount() == 1);

    std::array<uint8_t, 8> observed{};
    assert(memory.read(dataBase, observed.data(), observed.size()));
    uint64_t value = 0;
    for (size_t i = 0; i < observed.size(); ++i)
        value |= uint64_t{observed[i]} << (8 * i);
    assert(value == expected);
}

void testA64BarrierCrmPreservationInIr() {
    constexpr std::array<uint8_t, 16> options{{
        0x0, 0x1, 0x2, 0x3, 0x4, 0x5, 0x6, 0x7,
        0x8, 0x9, 0xA, 0xB, 0xC, 0xD, 0xE, 0xF
    }};
    Dynarmic::IR::Block block{Dynarmic::IR::LocationDescriptor{0}};
    Dynarmic::A64::IREmitter emitter(block);
    for (uint8_t option : options) {
        emitter.DataMemoryBarrier(emitter.Imm8(option));
        emitter.DataSynchronizationBarrier(emitter.Imm8(option));
    }
    assert(block.size() == options.size() * 2);
    auto instruction = block.begin();
    for (uint8_t option : options) {
        assert(instruction != block.end());
        assert(instruction->GetOpcode() == Dynarmic::IR::Opcode::A64DataMemoryBarrier);
        assert(instruction->GetArg(0).GetU8() == option);
        ++instruction;
        assert(instruction != block.end());
        assert(instruction->GetOpcode() == Dynarmic::IR::Opcode::A64DataSynchronizationBarrier);
        assert(instruction->GetArg(0).GetU8() == option);
        ++instruction;
    }
    assert(instruction == block.end());
}

void testA64BarrierOptionMatrix() {
    constexpr uint64_t codeBase = 0xF000;
    const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
    constexpr std::array<uint32_t, 12> options{{
        0x1, 0x2, 0x3, 0x5, 0x6, 0x7,
        0x9, 0xA, 0xB, 0xD, 0xE, 0xF
    }};
    constexpr size_t instructionCount = 50;
    std::array<uint8_t, instructionCount * 4> code{};
    size_t offset = 0;
    put32(code, offset, 0xD2800009); // MOVZ X9, #0
    offset += 4;
    for (uint32_t option : options) {
        put32(code, offset, 0xD50330BF | (option << 8)); // DMB <option>
        offset += 4;
        put32(code, offset, 0x91000529); // ADD X9, X9, #1
        offset += 4;
    }
    for (uint32_t option : options) {
        put32(code, offset, 0xD503309F | (option << 8)); // DSB <option>
        offset += 4;
        put32(code, offset, 0x91000529); // ADD X9, X9, #1
        offset += 4;
    }
    put32(code, offset, 0xD4000001); // SVC #0
    offset += 4;
    assert(offset == code.size());

    MappedGuestAddressSpace memory(4096);
    assert(memory.map(codeBase, code.size(), rx, code.data()));
    DynarmicA64Adapter adapter(memory);
    assert(adapter.valid());
    auto state = initialState(codeBase);
    assert(adapter.restoreThread(state));
    const auto exit = adapter.runSlice(2000);
    assert(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0);
    A64ThreadState saved{};
    assert(adapter.saveThread(saved));
    assert(saved.x[9] == 24);
}



void testGuestThreadStartupExceptionContextLayout() {
    using peanuts::runtime::GuestA64ExceptionContext;
    using peanuts::runtime::makeGuestA64ExceptionContext;

    static_assert(sizeof(GuestA64ExceptionContext) == 0x120);
    static_assert(peanuts::runtime::kGuestA64StackParametersSize == 0x140);
    static_assert(peanuts::runtime::kGuestA64StackParametersDisableCountOffset == 0x28);
    static_assert(peanuts::runtime::kGuestA64StackParametersThreadContextOffset == 0x40);

    A64ThreadState state{};
    for (size_t i = 0; i < 31; ++i)
        state.x[i] = 0xA500000000000000ull + i;
    state.sp = 0x7000;
    state.pc = 0x123456780;
    state.pstate = 0xA0000000u; // Exercise NZCV preservation in the PSR slot.
    state.tpidrEl0 = 0x1122334455667788ull;
    // TPIDRRO_EL0 and SIMD state are maintained outside KExceptionContext.
    state.tpidrroEl0 = 0x8877665544332211ull;
    state.fpcr = 0x01000000;
    state.fpsr = 1;
    state.q[31][0] = 0xDEADBEEFCAFEBABEull;

    const GuestA64ExceptionContext frame = makeGuestA64ExceptionContext(state);
    assert(frame.sp == state.sp);
    assert(frame.pc == state.pc);
    assert(frame.psr == state.pstate);
    assert(frame.write == 0);
    assert(frame.tpidr == state.tpidrEl0);
    assert(frame.reserved == 0);
    for (size_t i = 0; i < 31; ++i)
        assert(frame.x[i] == state.x[i]);

    // Verify the byte offsets consumed by Atmosphere's EL1 startup assembly,
    // not just the C++ member values.
    const auto* bytes = reinterpret_cast<const uint8_t*>(&frame);
    const auto read64 = [bytes](size_t offset) {
        uint64_t value = 0;
        std::memcpy(&value, bytes + offset, sizeof(value));
        return value;
    };
    const auto read32 = [bytes](size_t offset) {
        uint32_t value = 0;
        std::memcpy(&value, bytes + offset, sizeof(value));
        return value;
    };
    assert(read64(0x000) == state.x[0]);
    assert(read64(0x090) == state.x[18]);
    assert(read64(0x0F0) == state.x[30]);
    assert(read64(0x0F8) == state.sp);
    assert(read64(0x100) == state.pc);
    assert(read32(0x108) == state.pstate);
    assert(read32(0x10C) == 0);
    assert(read64(0x110) == state.tpidrEl0);
    assert(read64(0x118) == 0);
}

bool fixedGuestThreadRandomBytes(void* destination, size_t size) noexcept {
    if (destination == nullptr || size != sizeof(uint64_t)) return false;
    constexpr uint64_t value = 0x0123456789ABCDEEull;
    std::memcpy(destination, &value, sizeof(value));
    return true;
}

bool failingGuestThreadRandomBytes(void*, size_t) noexcept {
    return false;
}

void testGuestThreadCfiValueGeneration() {
    uint64_t value = UINT64_MAX;
    assert(peanuts::runtime::generateGuestThreadCfiValue(
        value, fixedGuestThreadRandomBytes));
    assert(value == 0x0123456789ABCDEFull);
    assert((value & 1u) == 1u);

    value = UINT64_MAX;
    assert(!peanuts::runtime::generateGuestThreadCfiValue(
        value, failingGuestThreadRandomBytes));
    assert(value == 0);
    assert(!peanuts::runtime::generateGuestThreadCfiValue(value, nullptr));
    assert(value == 0);
}

void testGuestThreadCfiEntropyFailureDoesNotPublishThread() {
    using peanuts::runtime::GuestProcessExecutor;
    using peanuts::runtime::GuestProcessSyncRuntime;
    using CreateResult = peanuts::runtime::GuestThreadSvcAbi::CreateResult;
    using Handle = GuestProcessSyncRuntime::Handle;

    GuestProcessExecutor process(failingGuestThreadRandomBytes);
    auto memory = std::make_unique<MappedGuestAddressSpace>(0x4000);
    assert(process.create(std::move(memory)));
    assert(process.beginLoading() && process.finishLoading());

    auto parent = initialState(0x1000);
    assert(process.addThread(1, parent));
    Handle parentHandle = 0;
    assert(process.guestThreadHandle(1, parentHandle));

    uint64_t childId = UINT64_MAX;
    Handle childHandle = UINT32_MAX;
    assert(process.createGuestThread(
        1, 0x1000, 0x55, 0x7000, 24, 0, childId, childHandle) ==
        CreateResult::OutOfResource);
    assert(childId == 0 && childHandle == 0);

    // Entropy failure occurs before publishing a child or allocating its
    // adapter, processor slot, synchronization handle, or TLS region.
    assert(process.threadCount() == 1);
    assert(process.activeAdapterCount() == 1);
    assert(process.activeProcessorSlotCount() == 1);
    assert(process.threadLocalRegionCount() == 1);

    assert(process.terminateThread(1));
    assert(process.reapExitedThread(1));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(parentHandle); }));
    assert(process.threadCount() == 0);
    assert(process.activeAdapterCount() == 0);
    assert(process.activeProcessorSlotCount() == 0);
    assert(process.threadLocalRegionCount() == 0);
    process.reset();
}

void testGuestThreadTlsAccessAndReclamationStress() {
    using peanuts::runtime::GuestProcessExecutor;
    using peanuts::runtime::GuestProcessSyncRuntime;
    using CreateResult = peanuts::runtime::GuestThreadSvcAbi::CreateResult;
    using Session = peanuts::runtime::GuestProcessSession;
    using Handle = GuestProcessSyncRuntime::Handle;

    constexpr uint64_t kCode = 0x1000;
    constexpr uint64_t kTlsDataOffset = 0x40;
    constexpr uint64_t kTlsCfiOffset = 0x48;
    constexpr uint64_t kCycles = 256;
    const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;

    // MRS X1, TPIDRRO_EL0; STR X0, [X1, #0x40];
    // LDR X2, [X1, #0x40]; STR X18, [X1, #0x48]; SVC #0.
    // The guest executes a real X18 read and persists it in its own TLS slot.
    std::array<uint8_t, 20> code{};
    put32(code, 0, 0xD53BD061);
    put32(code, 4, 0xF9002020);
    put32(code, 8, 0xF9402022);
    put32(code, 12, 0xF9002432);
    put32(code, 16, 0xD4000001);

    auto memory = std::make_unique<MappedGuestAddressSpace>(0x40000);
    assert(memory->map(kCode, code.size(), rx, code.data()));

    GuestProcessExecutor process;
    assert(process.create(std::move(memory)));
    assert(process.beginLoading() && process.finishLoading());

    auto parent = initialState(kCode);
    parent.fpcr = 0x01000000;
    parent.fpsr = 0x00000001;
    assert(process.addThread(1, parent));
    Handle parentHandle = 0;
    assert(process.guestThreadHandle(1, parentHandle));

    auto createChild = [&](uint64_t argument, uint64_t& id, Handle& handle,
                           uint64_t& tlsAddress, uint64_t& cfiValue) {
        assert(process.createGuestThread(1, kCode + 1, argument, 0x700F, 24, 0,
            id, handle) == CreateResult::Created);
        GuestProcessExecutor::ThreadRecord record{};
        assert(process.thread(id, record));
        assert(record.state == Session::ThreadState::Initialized);
        assert(record.context.pc == kCode);
        assert(record.context.x[0] == argument);
        assert(record.context.sp == 0x7000);
        assert(record.context.pstate == 0);
        assert(record.context.fpcr == parent.fpcr);
        assert(record.context.fpsr == parent.fpsr);
        assert(record.context.tpidrEl0 == 0);
        assert(record.context.tpidrroEl0 != 0);
        assert(record.context.tpidrroEl0 != tlsAddress);
        assert(record.context.x[18] != 0);
        assert((record.context.x[18] & 1u) == 1u);
        cfiValue = record.context.x[18];
        for (size_t i = 1; i < 31; ++i) {
            if (i != 18) assert(record.context.x[i] == 0);
        }
        for (const auto& q : record.context.q) assert(q[0] == 0 && q[1] == 0);
        tlsAddress = record.context.tpidrroEl0;
        assert(process.startGuestThread(handle) ==
               GuestProcessExecutor::GuestThreadStartResult::Started);
    };

    uint64_t childA = 0, childB = 0;
    Handle handleA = 0, handleB = 0;
    uint64_t tlsA = 0, tlsB = 0;
    uint64_t cfiA = 0, cfiB = 0;
    createChild(0x1111222233334444ull, childA, handleA, tlsA, cfiA);
    createChild(0xAAAABBBBCCCCDDDDull, childB, handleB, tlsB, cfiB);
    assert(tlsA != tlsB);
    assert(process.threadLocalRegionCount() == 3);

    auto exit = process.runSlice(childA, 100);
    assert(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0);
    Session::ThreadRecord savedA{};
    assert(process.thread(childA, savedA));
    assert(savedA.context.x[1] == tlsA);
    assert(savedA.context.x[2] == 0x1111222233334444ull);
    assert(savedA.context.x[18] == cfiA);

    exit = process.runSlice(childB, 100);
    assert(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0);
    Session::ThreadRecord savedB{};
    assert(process.thread(childB, savedB));
    assert(savedB.context.x[1] == tlsB);
    assert(savedB.context.x[2] == 0xAAAABBBBCCCCDDDDull);
    assert(savedB.context.x[18] == cfiB);

    auto readTlsValueAt = [&](uint64_t address, uint64_t offset,
                              uint64_t expected) {
        std::array<uint8_t, sizeof(uint64_t)> bytes{};
        assert(process.addressSpaceUnsafe()->read(
            address + offset, bytes.data(), bytes.size()));
        uint64_t observed = 0;
        for (size_t i = 0; i < bytes.size(); ++i)
            observed |= uint64_t{bytes[i]} << (i * 8u);
        assert(observed == expected);
    };
    auto readTlsValue = [&](uint64_t address, uint64_t expected) {
        readTlsValueAt(address, kTlsDataOffset, expected);
    };
    readTlsValue(tlsA, 0x1111222233334444ull);
    readTlsValue(tlsB, 0xAAAABBBBCCCCDDDDull);
    readTlsValueAt(tlsA, kTlsCfiOffset, cfiA);
    readTlsValueAt(tlsB, kTlsCfiOffset, cfiB);

    // Retiring one thread must revoke its slot immediately even though the
    // sibling keeps the shared 4 KiB TLS page mapped.
    assert(process.terminateThread(childA));
    assert(process.threadLocalRegionCount() == 2);
    std::array<uint8_t, sizeof(uint64_t)> staleBytes{};
    assert(!process.addressSpaceUnsafe()->read(
        tlsA + kTlsDataOffset, staleBytes.data(), staleBytes.size()));
    assert(!process.addressSpaceUnsafe()->validateWrite(
        tlsA + kTlsDataOffset, staleBytes.size()));
    assert(process.reapExitedThread(childA));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(handleA); }));
    assert(process.threadCount() == 2);
    assert(process.activeAdapterCount() == 2);
    assert(process.activeProcessorSlotCount() == 2);

    // Repeated real Dynarmic create/start/guest-TLS-access/terminate/reap cycles.
    // The released slot is reused at the same VA, but begins zeroed and is
    // inaccessible between owners.
    uint64_t expectedReusedTls = tlsA;
    for (uint64_t i = 0; i < kCycles; ++i) {
        const uint64_t value = 0x9000000000000000ull | (i + 1);
        uint64_t id = 0, tls = 0;
        Handle handle = 0;
        uint64_t cfi = 0;
        createChild(value, id, handle, tls, cfi);
        assert(tls == expectedReusedTls);
        std::array<uint8_t, sizeof(uint64_t)> zeroed{};
        assert(process.addressSpaceUnsafe()->read(
            tls + kTlsDataOffset, zeroed.data(), zeroed.size()));
        for (uint8_t byte : zeroed) assert(byte == 0);

        exit = process.runSlice(id, 100);
        assert(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0);
        Session::ThreadRecord saved{};
        assert(process.thread(id, saved));
        assert(saved.context.x[1] == tls);
        assert(saved.context.x[2] == value);
        assert(saved.context.x[18] == cfi);
        readTlsValue(tls, value);
        readTlsValueAt(tls, kTlsCfiOffset, cfi);

        assert(process.terminateThread(id));
        assert(process.threadLocalRegionCount() == 2);
        assert(!process.addressSpaceUnsafe()->read(
            tls + kTlsDataOffset, staleBytes.data(), staleBytes.size()));
        assert(!process.addressSpaceUnsafe()->validateWrite(
            tls + kTlsDataOffset, staleBytes.size()));
        assert(process.reapExitedThread(id));
        assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(handle); }));
        assert(process.threadCount() == 2);
        assert(process.activeAdapterCount() == 2);
        assert(process.activeProcessorSlotCount() == 2);
        assert(process.threadLocalRegionCount() == 2);
    }

    assert(process.terminateThread(childB));
    assert(process.reapExitedThread(childB));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(handleB); }));
    assert(process.terminateThread(1));
    assert(process.reapExitedThread(1));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(parentHandle); }));
    assert(process.threadCount() == 0);
    assert(process.liveThreadCount() == 0);
    assert(process.activeAdapterCount() == 0);
    assert(process.activeProcessorSlotCount() == 0);
    assert(process.threadLocalRegionCount() == 0);
    process.reset();
}

void testExitedThreadReapRetriesFailedTlsRelease() {
    using peanuts::runtime::GuestProcessExecutor;
    using ThreadState = GuestProcessExecutor::Session::ThreadState;

    const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
    const std::array<uint8_t, 4> nop{{0x1F, 0x20, 0x03, 0xD5}};
    auto memory = std::make_unique<BlockingWriteAddressSpace>();
    auto* memoryView = memory.get();
    assert(memory->map(0x1000, nop.size(), rx, nop.data()));

    GuestProcessExecutor process;
    assert(process.create(std::move(memory)));
    assert(process.beginLoading() && process.finishLoading());
    assert(process.addThread(77, initialState(0x1000)));

    GuestProcessExecutor::ThreadRecord before{};
    assert(process.thread(77, before));
    const uint64_t tlsAddress = before.context.tpidrroEl0;
    assert(tlsAddress != 0);
    assert(process.threadLocalRegionCount() == 1);
    assert(process.activeAdapterCount() == 1);
    assert(process.activeProcessorSlotCount() == 1);

    // Force both the initial termination cleanup and the first scheduler
    // reap attempt to fail. The exited record must remain available for retry.
    memoryView->failNextTlsReleaseAttempts(2);
    peanuts::runtime::GuestRoundRobinScheduler<GuestProcessExecutor> scheduler(process);
    peanuts::runtime::CooperativeSyncDomain sync;
    assert(scheduler.terminateThreadWithSync(sync, 77));
    assert(process.threadLocalRegionCount() == 1);
    assert(process.activeAdapterCount() == 0);
    assert(process.activeProcessorSlotCount() == 0);
    assert(scheduler.pendingReapCount() == 1);

    GuestProcessExecutor::ThreadRecord retained{};
    assert(process.thread(77, retained));
    assert(retained.state == ThreadState::Exited);
    assert(process.threadCount() == 1);
    assert(process.threadLocalRegionCount() == 1);

    // The injected failures are exhausted. The next scheduler turn retries
    // TLS release before removing the session record and drains the retry queue.
    const auto retry = scheduler.runNextSlice(1);
    assert(retry.disposition ==
           peanuts::runtime::GuestRoundRobinScheduler<GuestProcessExecutor>::Disposition::Idle);
    assert(scheduler.pendingReapCount() == 0);
    assert(!process.thread(77, retained));
    assert(process.threadCount() == 0);
    assert(process.threadLocalRegionCount() == 0);
    std::array<uint8_t, sizeof(uint32_t)> stale{};
    assert(!process.addressSpaceUnsafe()->read(tlsAddress, stale.data(), stale.size()));

    peanuts::runtime::GuestProcessSyncRuntime::Handle handle = 0;
    assert(process.guestThreadHandle(77, handle));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.closeHandle(handle); }));
    assert(process.withSyncRuntime([&](auto& runtime) { return runtime.handleCount(); }) == 0);
    process.reset();
}
} // namespace

int main() {
    testGuestThreadCfiValueGeneration();
    testGuestThreadCfiEntropyFailureDoesNotPublishThread();
    testArithmeticStoreAndStateRoundTrip();
    testCodeCacheInvalidation();
    testExecuteAndDataPermissionFaults();
    testSessionOwnedExecutor();
    testExecutorProcessOwnershipAndChildExitIsolation();
    testProcessAddressSpaceOwnershipAndTerminalIsolation();
    testSharedProcessManagerIdentityAndIsolation();
    testConcurrentProcessManagerLifecycleStress();
    testConcurrentExecutorLifecycleIsolation();
    testConcurrentCallsOnSingleExecutorAreSerialized();
    testExecutorFaultIsTerminalAndPreservesFaultContext();
    testRepeatedExecutorSlicesAndCleanup();
    testRepeatedStaticElfProcessIsolation();
    testElfLoadedProcessMemoryIntegration();
    testGuestAddressSpaceIsolationAndBoundarySafety();
    testGuestMemoryCrossRegionTransfersAreAtomic();
    testGuestMemoryBudgetExhaustionAndRecovery();
    testSparseFourGiBMappingCommitsOnDemandAndReclaims();
    testExecutorIntegratedSvcDispatch();
    testGuestThreadCreateStartSvcValidationOrderAndAtomicity();
    testExecutorCreateThreadResourceBoundaries();
    testExecutorGuestThreadCoreAffinityPolicy();
    testExecutorAppliesParsedNpdmThreadProfile();
    testGuestThreadStartupExceptionContextLayout();
    testGuestThreadStartupTpidrroAndThreadHandle();
    testGuestThreadTlsAccessAndReclamationStress();
    testExitedThreadReapRetriesFailedTlsRelease();
    testCooperativeGuestThreadsShareProcessMemory();
    testCooperativeSynchronizationDomain();
    testA64ExclusiveLoadStoreAcrossGuestSlices();
    testA64ExclusiveStoreTransactionBlocksConcurrentExclusiveLoad();
    testA64TwoProcessorExclusiveReservationCompetition();
    testA64UnrelatedOrdinaryStoreConservativelyInvalidatesReservations();
    testGuestProcessorSlotReuseClearsExclusiveState();
    testA64ExclusiveClearSemantics();
    testA64BarrierInstructionsAndIsbDispatch();
    testA64BarrierOptionMatrix();
    testA64BarrierCrmPreservationInIr();
    return 0;
}
