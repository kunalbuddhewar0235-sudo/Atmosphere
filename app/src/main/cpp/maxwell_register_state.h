#pragma once
#include "maxwell_decoder.h"
#include <cstddef>
#include <cstdint>
#include <string>
#include <unordered_map>

namespace peanuts::maxwell {
// Generic storage for decoded method writes. It deliberately assigns no
// Tegra register semantics and never submits commands to Vulkan.
class RegisterState {
public:
    bool apply(const DecodeResult& decoded, size_t maxRegisters = 65536);
    bool read(uint8_t subchannel, uint16_t method, uint32_t& value) const;
    size_t registerCount() const { return values_.size(); }
    size_t writeCount() const { return writeCount_; }
    const std::string& error() const { return error_; }
    void clear();
private:
    static uint32_t key(uint8_t subchannel, uint16_t method);
    std::unordered_map<uint32_t, uint32_t> values_;
    size_t writeCount_ = 0;
    std::string error_;
};
}
