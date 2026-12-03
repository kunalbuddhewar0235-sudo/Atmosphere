#pragma once
#include "maxwell_decoder.h"
#include "tegra_gpu_buffer_validation.h"
#include <cstddef>
#include <cstdint>
#include <string>

namespace peanuts::maxwell {

// Reads a bounded pushbuffer from a currently mapped guest GPU VA allocation,
// converts its little-endian words, then invokes the existing packet decoder.
// This is a metadata-backed ingestion path, not hardware GMMU translation.
bool decodeMappedPushbuffer(
    const peanuts::gpu::TegraGpuBufferValidation& buffers,
    uint64_t guestGpuVa,
    size_t wordCount,
    DecodeResult& output,
    std::string& error,
    size_t maxWords = 1048576u,
    size_t maxWrites = 65536u);

} // namespace peanuts::maxwell
