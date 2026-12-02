#pragma once
#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace peanuts::gpu {
constexpr uint64_t kGuestGpuAddressLimit = (uint64_t{1} << 40u);
constexpr size_t kMaxGuestGpuRegions = 256;

struct MemoryReport {
    bool ok = false;
    std::string error;
    size_t bytes = 0;
};

class GuestGpuMemory {
public:
    MemoryReport map(uint64_t guestBase, const uint8_t* source, size_t size);
    MemoryReport unmap(uint64_t guestBase);
    MemoryReport read(uint64_t guestAddress, uint8_t* destination, size_t size) const;
    size_t regionCount() const { return regions_.size(); }
    size_t mappedBytes() const;
    void clear();

private:
    struct Region {
        uint64_t base = 0;
        std::vector<uint8_t> bytes;
    };
    std::vector<Region> regions_;
};
}
