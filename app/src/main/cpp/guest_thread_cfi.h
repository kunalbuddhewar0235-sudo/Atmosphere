#pragma once

#include <cerrno>
#include <cstddef>
#include <cstdint>
#include <fcntl.h>
#include <unistd.h>

namespace peanuts::runtime {

using GuestThreadRandomBytesProvider = bool (*)(void*, size_t) noexcept;

// Use the operating system's cryptographic random device. Failure is explicit:
// callers must not silently fall back to a predictable CFI value.
inline bool readGuestSecureRandomBytes(void* destination, size_t size) noexcept {
    if (destination == nullptr && size != 0) return false;

    const int descriptor = ::open("/dev/urandom", O_RDONLY);
    if (descriptor < 0) return false;

    auto* output = static_cast<uint8_t*>(destination);
    size_t completed = 0;
    while (completed < size) {
        const ssize_t count =
            ::read(descriptor, output + completed, size - completed);
        if (count < 0 && errno == EINTR) continue;
        if (count <= 0) {
            (void)::close(descriptor);
            return false;
        }
        completed += static_cast<size_t>(count);
    }

    (void)::close(descriptor);
    return true;
}

// Atmosphère initializes the 64-bit user-thread X18 CFI value as a random
// 64-bit value with bit zero forced on. Preserve that observable contract.
inline bool generateGuestThreadCfiValue(
    uint64_t& outValue,
    GuestThreadRandomBytesProvider provider = readGuestSecureRandomBytes) noexcept {
    outValue = 0;
    if (provider == nullptr) return false;

    uint64_t randomValue = 0;
    if (!provider(&randomValue, sizeof(randomValue))) return false;

    outValue = randomValue | uint64_t{1};
    return true;
}

} // namespace peanuts::runtime
