#include "static_elf64_aarch64_loader.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <vector>

namespace {
void put16(std::vector<uint8_t>& b, size_t o, uint16_t v) {
    b[o] = static_cast<uint8_t>(v); b[o+1] = static_cast<uint8_t>(v >> 8u);
}
void put32(std::vector<uint8_t>& b, size_t o, uint32_t v) {
    for (size_t i=0;i<4;i++) b[o+i]=static_cast<uint8_t>(v >> (8u*i));
}
void put64(std::vector<uint8_t>& b, size_t o, uint64_t v) {
    for (size_t i=0;i<8;i++) b[o+i]=static_cast<uint8_t>(v >> (8u*i));
}
std::vector<uint8_t> fixture() {
    std::vector<uint8_t> elf(0x1008, 0);
    elf[0]=0x7f; elf[1]='E'; elf[2]='L'; elf[3]='F';
    elf[4]=2; elf[5]=1; elf[6]=1;
    put16(elf,16,2); put16(elf,18,183); put32(elf,20,1);
    put64(elf,24,0x10000); put64(elf,32,64);
    put16(elf,52,64); put16(elf,54,56); put16(elf,56,1);
    put32(elf,64,1); put32(elf,68,5); put64(elf,72,0x1000);
    put64(elf,80,0x10000); put64(elf,88,0);
    put64(elf,96,8); put64(elf,104,0x1000); put64(elf,112,0x1000);
    // MOVZ X0, #42; SVC #0
    put32(elf,0x1000,0xd2800540); put32(elf,0x1004,0xd4000001);
    return elf;
}
}
int main() {
    using namespace peanuts::cpu;
    using namespace peanuts::runtime;
    auto elf=fixture();
    MappedGuestAddressSpace memory(4*1024*1024);
    StaticElfLoadResult loaded{};
    std::string error;
    assert(loadStaticElf64Aarch64(elf.data(),elf.size(),memory,loaded,&error));
    assert(error.empty());
    assert(loaded.entryPoint==0x10000);
    assert(loaded.stackPointer==0x70100000);
    assert(loaded.segmentCount==1);
    assert(loaded.mappedImageBytes==4096);
    uint32_t insn=0;
    assert(memory.fetchCode(0x10000,insn) && insn==0xd2800540);
    assert(memory.fetchCode(0x10004,insn) && insn==0xd4000001);
    uint8_t byte=1;
    assert(memory.read(0x10008,&byte,1) && byte==0); // zero-filled BSS
    assert(!memory.write(0x10000,&byte,1)); // RX mapping
    assert(memory.read(loaded.stackPointer-16,&byte,1) && byte==0);
    assert(!memory.fetchCode(loaded.stackPointer-4,insn)); // NX stack

    auto bad=elf; bad[5]=2;
    MappedGuestAddressSpace badMemory(4*1024*1024);
    assert(!loadStaticElf64Aarch64(bad.data(),bad.size(),badMemory,loaded,&error));
    assert(!error.empty() && badMemory.mappingCount()==0);

    bad=elf; put16(bad,18,62);
    assert(!loadStaticElf64Aarch64(bad.data(),bad.size(),badMemory,loaded,&error));
    bad=elf; put32(bad,64,3); // PT_INTERP
    assert(!loadStaticElf64Aarch64(bad.data(),bad.size(),badMemory,loaded,&error));
    bad=elf; put64(bad,104,4); // filesz > memsz
    assert(!loadStaticElf64Aarch64(bad.data(),bad.size(),badMemory,loaded,&error));
    bad=elf; put64(bad,24,0x20000); // entry not inside executable segment
    assert(!loadStaticElf64Aarch64(bad.data(),bad.size(),badMemory,loaded,&error));
    bad=elf; put32(bad,68,7); // W+X
    assert(!loadStaticElf64Aarch64(bad.data(),bad.size(),badMemory,loaded,&error));
    bad=elf; put64(bad,72,static_cast<uint64_t>(bad.size())+1);
    assert(!loadStaticElf64Aarch64(bad.data(),bad.size(),badMemory,loaded,&error));
    return 0;
}
