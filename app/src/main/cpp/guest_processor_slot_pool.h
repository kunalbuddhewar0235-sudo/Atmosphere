#pragma once
#include <algorithm>
#include <cstddef>
#include <vector>

namespace peanuts::runtime {

// Reuses processor IDs after JIT teardown and still permits reuse when the
// monotonically issued ID counter has reached the pool capacity.
class GuestProcessorSlotPool {
public:
    explicit GuestProcessorSlotPool(size_t capacity) : capacity_(capacity) {
        // release() is used during rollback paths; reserve once so returning an
        // acquired slot cannot itself allocate and strand the slot on failure.
        free_.reserve(capacity_);
    }

    bool acquire(size_t& processorId) {
        if (!free_.empty()) {
            processorId = free_.back();
            free_.pop_back();
            return true;
        }
        if (next_ >= capacity_) return false;
        processorId = next_++;
        return true;
    }

    bool release(size_t processorId) {
        if (processorId >= next_ ||
            std::find(free_.begin(), free_.end(), processorId) != free_.end())
            return false;
        free_.push_back(processorId);
        return true;
    }

    void reset() {
        next_ = 0;
        free_.clear();
    }

    size_t capacity() const { return capacity_; }
    size_t inUse() const { return next_ - free_.size(); }

private:
    size_t capacity_ = 0;
    size_t next_ = 0;
    std::vector<size_t> free_;
};

} // namespace peanuts::runtime
