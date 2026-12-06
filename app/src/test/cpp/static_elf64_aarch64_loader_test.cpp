#include "static_elf64_aarch64_loader.h"

#include <cassert>
#include <cstdio>
#include <cstdint>
#include <limits>
#include <string>
#include <vector>

namespace {
void put16(std::vector<uint8_t>& b, size_t o, uint16_t v) {
    b[o] = static_cast<uint8_t>(v);
    b[o + 1] = static_cast<uint8_t>(v >> 8u);
}
void put32(std::vector<uint8_t>& b, size_t o, uint32_t v) {
    for (size_t i = 0; i < 4; ++i)
        b[o + i] = static_cast<uint8_t>(v >> (8u * i));
}
void put64(std::vector<uint8_t>& b, size_t o, uint64_t v) {
    for (size_t i = 0; i < 8; ++i)
        b[o + i] = static_cast<uint8_t>(v >> (8u * i));
}
std::vector<uint8_t> fixture() {
    std::vector<uint8_t> elf(0x1008, 0);
    elf[0] = 0x7f; elf[1] = 'E'; elf[2] = 'L'; elf[3] = 'F';
    elf[4] = 2; elf[5] = 1; elf[6] = 1;
    put16(elf, 16, 2); put16(elf, 18, 183); put32(elf, 20, 1);
    put64(elf, 24, 0x10000); put64(elf, 32, 64);
    put16(elf, 52, 64); put16(elf, 54, 56); put16(elf, 56, 1);
    put32(elf, 64, 1); put32(elf, 68, 5); put64(elf, 72, 0x1000);
    put64(elf, 80, 0x10000); put64(elf, 88, 0);
    put64(elf, 96, 8); put64(elf, 104, 0x1000); put64(elf, 112, 0x1000);
    // MOVZ X0, #42; SVC #0
    put32(elf, 0x1000, 0xd2800540); put32(elf, 0x1004, 0xd4000001);
    return elf;
}
void expectRejected(const std::vector<uint8_t>& elf, size_t budget = 4 * 1024 * 1024) {
    using namespace peanuts::cpu;
    using namespace peanuts::runtime;
    MappedGuestAddressSpace memory(budget);
    StaticElfLoadResult loaded{};
    loaded.entryPoint = 0xfeed;
    loaded.stackPointer = 0xbeef;
    loaded.segmentCount = 99;
    loaded.mappedImageBytes = 99;
    std::string error = "stale error";
    static size_t rejectionCase = 0;
    ++rejectionCase;
    const bool accepted = loadStaticElf64Aarch64(
        elf.empty() ? nullptr : elf.data(), elf.size(), memory, loaded, &error);
    if (accepted) {
        std::fprintf(stderr, "unexpectedly accepted rejection case %zu (image size %zu, budget %zu)\\n",
                     rejectionCase, elf.size(), budget);
    }
    assert(!accepted);
    assert(!error.empty());
    assert(memory.mappingCount() == 0);
    assert(memory.mappedBytes() == 0);
    assert(loaded.entryPoint == 0 && loaded.stackPointer == 0);
    assert(loaded.segmentCount == 0 && loaded.mappedImageBytes == 0);
}
}

int main() {
    using namespace peanuts::cpu;
    using namespace peanuts::runtime;
    auto elf = fixture();
    MappedGuestAddressSpace memory(4 * 1024 * 1024);
    StaticElfLoadResult loaded{};
    std::string error;
    assert(loadStaticElf64Aarch64(elf.data(), elf.size(), memory, loaded, &error));
    assert(error.empty());
    assert(loaded.entryPoint == 0x10000);
    assert(loaded.stackPointer == 0x70100000);
    assert(loaded.segmentCount == 1);
    assert(loaded.mappedImageBytes == 4096);
    assert(memory.mappingCount() == 2);
    assert(memory.mappedBytes() == 4096 + 1024 * 1024);
    uint32_t insn = 0;
    assert(memory.fetchCode(0x10000, insn) && insn == 0xd2800540);
    assert(memory.fetchCode(0x10004, insn) && insn == 0xd4000001);
    uint8_t byte = 1;
    assert(memory.read(0x10008, &byte, 1) && byte == 0); // zero-filled BSS
    assert(!memory.write(0x10000, &byte, 1)); // RX mapping
    assert(memory.read(loaded.stackPointer - 16, &byte, 1) && byte == 0);
    assert(!memory.fetchCode(loaded.stackPointer - 4, insn)); // NX stack

    // A loaded address space cannot be reused as a destination.
    StaticElfLoadResult second{};
    assert(!loadStaticElf64Aarch64(elf.data(), elf.size(), memory, second, &error));
    assert(memory.mappingCount() == 2 && memory.mappedBytes() == 4096 + 1024 * 1024);

    // Two non-overlapping PT_LOAD mappings preserve per-segment permissions.
    auto two = elf;
    two.resize(0x2004, 0);
    put16(two, 56, 2);
    put32(two, 120, 1); put32(two, 124, 6); // PT_LOAD, RW
    put64(two, 128, 0x2000); put64(two, 136, 0x12000);
    put64(two, 144, 0); put64(two, 152, 4); put64(two, 160, 0x1000);
    put64(two, 168, 0x1000); put32(two, 0x2000, 0x12345678);
    MappedGuestAddressSpace twoMemory(4 * 1024 * 1024);
    assert(loadStaticElf64Aarch64(two.data(), two.size(), twoMemory, loaded, &error));
    assert(loaded.segmentCount == 2 && twoMemory.mappingCount() == 3);
    uint8_t word[4]{};
    assert(twoMemory.read(0x12000, word, sizeof(word)));
    assert(word[0] == 0x78 && word[1] == 0x56 && word[2] == 0x34 && word[3] == 0x12);
    assert(!twoMemory.fetchCode(0x12000, insn)); // RW segment is not executable

    // Header and input bounds.
    expectRejected({});
    expectRejected(std::vector<uint8_t>(63, 0));
    auto bad = elf; bad[0] = 0;
    expectRejected(bad);
    bad = elf; bad[4] = 1; expectRejected(bad);
    bad = elf; bad[5] = 2; expectRejected(bad);
    bad = elf; bad[6] = 0; expectRejected(bad);
    bad = elf; put16(bad, 16, 3); expectRejected(bad);
    bad = elf; put16(bad, 18, 62); expectRejected(bad);
    bad = elf; put32(bad, 20, 0); expectRejected(bad);
    bad = elf; put16(bad, 52, 63); expectRejected(bad);
    bad = elf; put16(bad, 54, 55); expectRejected(bad);
    bad = elf; put64(bad, 32, std::numeric_limits<uint64_t>::max() - 8); expectRejected(bad);
    bad = elf; put16(bad, 56, 0); expectRejected(bad);
    bad = elf; put16(bad, 56, 129); expectRejected(bad);
    bad = elf; put16(bad, 56, 2); put64(bad, 32, bad.size() - 55); expectRejected(bad); // table past EOF

    // Segment type, sizes, flags, ranges, alignment and entry validation.
    bad = elf; put32(bad, 64, 3); expectRejected(bad); // PT_INTERP
    bad = elf; put32(bad, 64, 2); expectRejected(bad); // PT_DYNAMIC
    bad = elf; put32(bad, 64, 7); expectRejected(bad); // PT_TLS
    bad = elf; put32(bad, 64, 0); expectRejected(bad); // no PT_LOAD
    bad = elf; put64(bad, 104, 4); expectRejected(bad); // filesz > memsz
    bad = elf; put64(bad, 104, 0); expectRejected(bad); // empty memsz
    bad = elf; put64(bad, 72, static_cast<uint64_t>(bad.size()) + 1); expectRejected(bad);
    bad = elf; put64(bad, 80, std::numeric_limits<uint64_t>::max() - 3); expectRejected(bad);
    bad = elf; put64(bad, 80, 0x60000000); expectRejected(bad); // outside VA window
    bad = elf; put64(bad, 112, 3); expectRejected(bad); // non-power-of-two p_align
    bad = elf; put64(bad, 112, 0x2000); expectRejected(bad); // incongruent p_align
    bad = elf; put64(bad, 80, 0x10004); expectRejected(bad); // page congruence
    bad = elf; put64(bad, 24, 0x20000); expectRejected(bad); // entry not executable
    bad = elf; put64(bad, 24, 0x10002); expectRejected(bad); // unaligned entry
    bad = elf; put32(bad, 68, 7); expectRejected(bad); // W+X
    bad = elf; put32(bad, 68, 0); expectRejected(bad); // no permissions
    bad = elf; put32(bad, 68, 0x10); expectRejected(bad); // unknown permission bit

    // PT_LOAD page overlap is rejected even when byte ranges do not overlap.
    bad = elf;
    bad.resize(0x2004, 0);
    put16(bad, 56, 2);
    put32(bad, 120, 1); put32(bad, 124, 4);
    put64(bad, 128, 0x1800); put64(bad, 136, 0x10800);
    put64(bad, 152, 4); put64(bad, 160, 0x1000); put64(bad, 168, 0x1000);
    expectRejected(bad);

    // The loader refuses an undersized budget and leaves it untouched.
    expectRejected(elf, 1024 * 1024);

    // A PT_GNU_STACK request for execute permission is rejected.
    bad = elf;
    bad.resize(0x1040, 0);
    put16(bad, 56, 2);
    put32(bad, 120, 0x6474e551u); put32(bad, 124, 7);
    expectRejected(bad);

    // Oversized images are rejected before parsing.
    expectRejected(std::vector<uint8_t>(32 * 1024 * 1024 + 1, 0));
    return 0;
}
