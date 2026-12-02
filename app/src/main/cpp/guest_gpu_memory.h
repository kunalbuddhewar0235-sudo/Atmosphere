#pragma once
#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace peanuts::gpu {

// CPU-backed guest GPU virtual-address space. This is an address-translation
// foundation only; it does not claim to create Vulkan device memory or submit
// Maxwell commands to the GPU.
enum class MemoryAccess : uint8_t { Read = 1, Write = 2, ReadWrite = 3 };

struct MemoryRegionInfo {
    uint64_t guestBase = 0;
    size_t size = 0;
    MemoryAccess access = MemoryAccess::ReadWrite;
};

class GuestGpuMemory {
public:
    explicit GuestGpuMemory(size_t maxTotalBytes = 64u * 1024u * 1024u,
                            size_t maxRegionBytes = 16u * 1024u * 1024u);

    bool map(uint64_t guestBase, size_t size, MemoryAccess access);
    bool unmap(uint64_t guestBase);
    bool read(uint64_t guestAddress, void* destination, size_t size) const;
    bool write(uint64_t guestAddress, const void* source, size_t size);
    bool contains(uint64_t guestAddress, size_t size, MemoryAccess access) const;
    size_t regionCount() const { return regions_.size(); }
    size_t allocatedBytes() const { return allocatedBytes_; }
    const std::string& error() const { return error_; }
    void clear();

private:
    struct Region {
        uint64_t base;
        std::vector<uint8_t> bytes;
        MemoryAccess access;
    };
    static bool permits(MemoryAccess actual, MemoryAccess requested);
    const Region* find(uint64_t address, size_t size) const;
    Region* find(uint64_t address, size_t size);
    bool validRange(uint64_t address, size_t size) const;

    std::vector<Region> regions_;
    size_t maxTotalBytes_;
    size_t maxRegionBytes_;
    size_t allocatedBytes_ = 0;
    std::string error_;
};

} // namespace peanuts::gpu
