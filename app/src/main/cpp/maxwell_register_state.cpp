#include "maxwell_register_state.h"

#include <limits>
#include <new>
#include <unordered_set>
#include <utility>

namespace peanuts::maxwell {
uint32_t RegisterState::key(uint8_t subchannel, uint16_t method) {
    return (static_cast<uint32_t>(subchannel) << 13u) | (method >> 2u);
}

bool RegisterState::apply(const DecodeResult& decoded, size_t maxRegisters) {
    error_.clear();
    if (!decoded.ok) {
        error_ = "decodeResultNotSuccessful";
        return false;
    }
    if (decoded.writes.size() >
        std::numeric_limits<size_t>::max() - writeCount_) {
        error_ = "writeCountOverflow";
        return false;
    }

    try {
        std::unordered_set<uint32_t> newKeys;
        newKeys.reserve(decoded.writes.size());
        for (const auto& write : decoded.writes) {
            if (write.subchannel > 7 || write.method > 0x7ffcu ||
                (write.method & 3u)) {
                error_ = "invalidMethodWrite";
                return false;
            }
            const auto k = key(write.subchannel, write.method);
            if (values_.find(k) == values_.end()) newKeys.insert(k);
        }
        if (newKeys.size() > maxRegisters ||
            values_.size() > maxRegisters - newKeys.size()) {
            error_ = "registerCapacityExceeded";
            return false;
        }

        // Build the entire update off to the side. A failed allocation while
        // inserting into the live map must not expose only part of this batch.
        auto candidate = values_;
        candidate.reserve(values_.size() + newKeys.size());
        for (const auto& write : decoded.writes)
            candidate[key(write.subchannel, write.method)] = write.value;

        values_.swap(candidate);
        writeCount_ += decoded.writes.size();
        return true;
    } catch (const std::bad_alloc&) {
        error_ = "allocationFailure";
        return false;
    }
}

bool RegisterState::read(uint8_t subchannel, uint16_t method, uint32_t& value) const {
    if (subchannel > 7 || method > 0x7ffcu || (method & 3u)) return false;
    const auto it = values_.find(key(subchannel, method));
    if (it == values_.end()) return false;
    value = it->second;
    return true;
}

void RegisterState::clear() {
    values_.clear();
    writeCount_ = 0;
    error_.clear();
}
}
