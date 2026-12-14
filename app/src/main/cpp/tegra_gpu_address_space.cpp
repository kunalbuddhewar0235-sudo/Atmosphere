#include "tegra_gpu_address_space.h"
#include <algorithm>
#include <limits>
#include <mutex>
#include <shared_mutex>

namespace peanuts::gpu {

bool TegraGpuAddressSpace::checkedEnd(uint64_t base, uint64_t size, uint64_t& end) {
    if (size == 0 || base > std::numeric_limits<uint64_t>::max() - size) return false;
    end = base + size;
    return true;
}

const TegraGpuAddressSpace::VaRegion* TegraGpuAddressSpace::findRegion(
    uint64_t base, uint64_t size) const {
    uint64_t end = 0;
    if (!checkedEnd(base, size, end)) return nullptr;
    for (const auto& region : vaRegions_) {
        uint64_t regionBytes = 0, regionEnd = 0;
        if (region.pageSize == 0 ||
            region.pageCount > std::numeric_limits<uint64_t>::max() / region.pageSize)
            continue;
        regionBytes = region.pageCount * region.pageSize;
        if (!checkedEnd(region.base, regionBytes, regionEnd)) continue;
        if (base >= region.base && end <= regionEnd) return &region;
    }
    return nullptr;
}

const TegraGpuAddressSpace::Reservation* TegraGpuAddressSpace::findReservation(
    uint64_t base, uint64_t size) const {
    uint64_t end = 0;
    if (!checkedEnd(base, size, end)) return nullptr;
    for (const auto& reservation : reservations_) {
        uint64_t reservationEnd = 0;
        if (checkedEnd(reservation.base, reservation.size, reservationEnd) &&
            base >= reservation.base && end <= reservationEnd) return &reservation;
    }
    return nullptr;
}

const TegraGpuAddressSpace::MemoryObject* TegraGpuAddressSpace::findMemory(uint32_t handle) const {
    for (const auto& object : memoryObjects_)
        if (object.handle == handle) return &object;
    return nullptr;
}

bool TegraGpuAddressSpace::addVaRegion(uint64_t base, uint32_t pageSize, uint64_t pageCount) {
    std::unique_lock<std::shared_mutex> lock(mutex_);
    error_.clear();
    if (pageSize == 0 || pageCount == 0 ||
        pageCount > std::numeric_limits<uint64_t>::max() / pageSize) {
        error_ = "invalidVaRegionGeometry"; return false;
    }
    const uint64_t bytes = pageCount * pageSize;
    uint64_t end = 0;
    if (!checkedEnd(base, bytes, end)) { error_ = "vaRegionOverflow"; return false; }
    for (const auto& region : vaRegions_) {
        uint64_t oldBytes = region.pageCount * static_cast<uint64_t>(region.pageSize), oldEnd = 0;
        if (checkedEnd(region.base, oldBytes, oldEnd) && base < oldEnd && region.base < end) {
            error_ = "overlappingVaRegion"; return false;
        }
    }
    vaRegions_.push_back({base, pageSize, pageCount});
    return true;
}

bool TegraGpuAddressSpace::registerMemory(uint32_t handle, uint64_t allocationSize,
                                             uint64_t allocationGeneration) {
    if (allocationGeneration == 0) {
        std::unique_lock<std::shared_mutex> lock(mutex_);
        error_ = "backedMemoryGenerationRequired";
        return false;
    }
    return registerMemoryInternal(handle, allocationSize, allocationGeneration);
}

bool TegraGpuAddressSpace::registerMetadataMemory(uint32_t handle, uint64_t allocationSize) {
    return registerMemoryInternal(handle, allocationSize, 0);
}

bool TegraGpuAddressSpace::registerMemoryInternal(uint32_t handle, uint64_t allocationSize,
                                                   uint64_t allocationGeneration) {
    std::unique_lock<std::shared_mutex> lock(mutex_);
    error_.clear();
    if (handle == 0 || allocationSize == 0) { error_ = "invalidMemoryObject"; return false; }
    if (findMemory(handle) != nullptr) { error_ = "duplicateMemoryHandle"; return false; }
    memoryObjects_.push_back({handle, allocationSize, allocationGeneration});
    return true;
}

bool TegraGpuAddressSpace::unregisterMemory(uint32_t handle) {
    std::unique_lock<std::shared_mutex> lock(mutex_);
    error_.clear();
    if (std::any_of(mappings_.begin(), mappings_.end(),
        [handle](const Mapping& mapping) { return mapping.memoryHandle == handle; })) {
        error_ = "memoryObjectStillMapped"; return false;
    }
    const auto it = std::find_if(memoryObjects_.begin(), memoryObjects_.end(),
        [handle](const MemoryObject& object) { return object.handle == handle; });
    if (it == memoryObjects_.end()) { error_ = "memoryHandleNotFound"; return false; }
    memoryObjects_.erase(it);
    return true;
}

bool TegraGpuAddressSpace::allocateSpace(uint64_t pages, uint32_t pageSize,
                                         uint64_t alignment, uint64_t& gpuVa) {
    // Treat the output as transactional: failure must not leave a caller's
    // previous successful GPU VA looking like the result of this allocation.
    gpuVa = 0;
    std::unique_lock<std::shared_mutex> lock(mutex_);
    error_.clear();
    if (pages == 0 || pageSize == 0 || alignment == 0 ||
        pages > std::numeric_limits<uint64_t>::max() / pageSize) {
        error_ = "invalidAllocationGeometry"; return false;
    }
    const uint64_t size = pages * pageSize;
    for (const auto& region : vaRegions_) {
        if (region.pageSize != pageSize) continue;
        uint64_t regionBytes = region.pageCount * static_cast<uint64_t>(pageSize);
        uint64_t regionEnd = 0;
        if (!checkedEnd(region.base, regionBytes, regionEnd)) continue;
        uint64_t candidate = region.base;
        const uint64_t remainder = candidate % alignment;
        if (remainder != 0) {
            const uint64_t delta = alignment - remainder;
            if (candidate > std::numeric_limits<uint64_t>::max() - delta) continue;
            candidate += delta;
        }
        while (candidate <= regionEnd && size <= regionEnd - candidate) {
            bool collision = false;
            uint64_t nextCandidate = candidate;
            for (const auto& reservation : reservations_) {
                uint64_t reservationEnd = 0;
                if (!checkedEnd(reservation.base, reservation.size, reservationEnd)) continue;
                if (candidate < reservationEnd && reservation.base < candidate + size) {
                    collision = true;
                    nextCandidate = reservationEnd;
                    break;
                }
            }
            if (!collision) {
                reservations_.push_back({candidate, size, pageSize});
                gpuVa = candidate;
                return true;
            }
            const uint64_t remainder2 = nextCandidate % alignment;
            if (remainder2 != 0) {
                const uint64_t delta = alignment - remainder2;
                if (nextCandidate > std::numeric_limits<uint64_t>::max() - delta) break;
                nextCandidate += delta;
            }
            candidate = nextCandidate;
        }
    }
    error_ = "noVaRegionSpaceAvailable";
    return false;
}

bool TegraGpuAddressSpace::freeSpace(uint64_t gpuVa, uint64_t pages, uint32_t pageSize) {
    std::unique_lock<std::shared_mutex> lock(mutex_);
    error_.clear();
    if (pages == 0 || pageSize == 0 ||
        pages > std::numeric_limits<uint64_t>::max() / pageSize) {
        error_ = "invalidFreeGeometry"; return false;
    }
    const uint64_t size = pages * pageSize;
    if (std::any_of(mappings_.begin(), mappings_.end(), [gpuVa, size](const Mapping& m) {
        uint64_t end = 0, mappingEnd = 0;
        return checkedEnd(gpuVa, size, end) && checkedEnd(m.gpuVa, m.size, mappingEnd) &&
               gpuVa < mappingEnd && m.gpuVa < end;
    })) { error_ = "reservationStillMapped"; return false; }
    const auto it = std::find_if(reservations_.begin(), reservations_.end(),
        [gpuVa, size, pageSize](const Reservation& r) {
            return r.base == gpuVa && r.size == size && r.pageSize == pageSize;
        });
    if (it == reservations_.end()) { error_ = "reservationNotFound"; return false; }
    reservations_.erase(it);
    return true;
}

bool TegraGpuAddressSpace::mapBufferAt(uint32_t memoryHandle, uint64_t bufferOffset,
                                        uint64_t mappingSize, uint64_t gpuVa) {
    std::unique_lock<std::shared_mutex> lock(mutex_);
    error_.clear();
    const MemoryObject* object = findMemory(memoryHandle);
    if (object == nullptr) { error_ = "memoryHandleNotFound"; return false; }
    uint64_t bufferEnd = 0, gpuEnd = 0;
    if (!checkedEnd(bufferOffset, mappingSize, bufferEnd) || bufferEnd > object->size ||
        !checkedEnd(gpuVa, mappingSize, gpuEnd)) {
        error_ = "invalidBufferMappingRange"; return false;
    }
    if (findReservation(gpuVa, mappingSize) == nullptr) {
        error_ = "gpuVaNotReserved"; return false;
    }
    for (const auto& mapping : mappings_) {
        uint64_t existingEnd = 0;
        if (checkedEnd(mapping.gpuVa, mapping.size, existingEnd) &&
            gpuVa < existingEnd && mapping.gpuVa < gpuEnd) {
            error_ = "gpuVaMappingOverlap"; return false;
        }
    }
    mappings_.push_back({gpuVa, mappingSize, memoryHandle, bufferOffset,
                         object->allocationGeneration});
    return true;
}

bool TegraGpuAddressSpace::unmapBuffer(uint64_t gpuVa) {
    std::unique_lock<std::shared_mutex> lock(mutex_);
    error_.clear();
    const auto it = std::find_if(mappings_.begin(), mappings_.end(),
        [gpuVa](const Mapping& mapping) { return mapping.gpuVa == gpuVa; });
    if (it == mappings_.end()) { error_ = "gpuMappingNotFound"; return false; }
    mappings_.erase(it);
    return true;
}

bool TegraGpuAddressSpace::resolve(uint64_t gpuVa, uint64_t size, ResolvedMapping& result) const {
    // Never leave a caller's previous successful mapping visible after a
    // failed resolve. Callers may reuse the same result object across probes.
    result = {};
    std::shared_lock<std::shared_mutex> lock(mutex_);
    uint64_t end = 0;
    if (!checkedEnd(gpuVa, size, end)) return false;
    for (const auto& mapping : mappings_) {
        uint64_t mappingEnd = 0;
        if (!checkedEnd(mapping.gpuVa, mapping.size, mappingEnd)) continue;
        if (gpuVa >= mapping.gpuVa && end <= mappingEnd) {
            result.memoryHandle = mapping.memoryHandle;
            result.bufferOffset = mapping.bufferOffset + (gpuVa - mapping.gpuVa);
            result.contiguousBytes = mappingEnd - gpuVa;
            result.allocationGeneration = mapping.allocationGeneration;
            return true;
        }
    }
    return false;
}

size_t TegraGpuAddressSpace::reservationCount() const {
    std::shared_lock<std::shared_mutex> lock(mutex_);
    return reservations_.size();
}

size_t TegraGpuAddressSpace::mappingCount() const {
    std::shared_lock<std::shared_mutex> lock(mutex_);
    return mappings_.size();
}

std::string TegraGpuAddressSpace::error() const {
    std::shared_lock<std::shared_mutex> lock(mutex_);
    return error_;
}

void TegraGpuAddressSpace::clear() {
    std::unique_lock<std::shared_mutex> lock(mutex_);
    mappings_.clear();
    reservations_.clear();
    memoryObjects_.clear();
    vaRegions_.clear();
    error_.clear();
}

} // namespace peanuts::gpu
