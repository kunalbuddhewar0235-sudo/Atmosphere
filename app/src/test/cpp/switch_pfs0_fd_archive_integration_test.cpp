#include "switch_pfs0_file_source.h"
#include "switch_pfs0_reader.h"

#include <cassert>
#include <cerrno>
#include <cstdlib>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <fcntl.h>
#include <string>
#include <sys/stat.h>
#include <unistd.h>
#include <vector>

namespace {
void put32(std::vector<uint8_t>& bytes, size_t offset, uint32_t value) {
    for (size_t i = 0; i < 4; ++i)
        bytes[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
}
void put64(std::vector<uint8_t>& bytes, size_t offset, uint64_t value) {
    put32(bytes, offset, static_cast<uint32_t>(value));
    put32(bytes, offset + 4, static_cast<uint32_t>(value >> 32u));
}
std::vector<uint8_t> makePfs0() {
    // One metadata-only NCA entry; payload is deliberately a tiny fixture,
    // not a real encrypted title content file.
    constexpr size_t header = 0x10;
    constexpr size_t entry = 0x18;
    const std::string name = "fixture.nca";
    const std::vector<uint8_t> payload{0xA1, 0xB2, 0xC3, 0xD4};
    std::vector<uint8_t> bytes(header + entry + name.size() + 1 + payload.size(), 0);
    bytes[0] = 'P'; bytes[1] = 'F'; bytes[2] = 'S'; bytes[3] = '0';
    put32(bytes, 4, 1);
    put32(bytes, 8, static_cast<uint32_t>(name.size() + 1));
    put64(bytes, header, 0);
    put64(bytes, header + 8, payload.size());
    put32(bytes, header + 16, 0);
    std::memcpy(bytes.data() + header + entry, name.c_str(), name.size() + 1);
    std::memcpy(bytes.data() + header + entry + name.size() + 1,
                payload.data(), payload.size());
    return bytes;
}
bool writeAll(int fd, const std::vector<uint8_t>& bytes) {
    size_t offset = 0;
    while (offset < bytes.size()) {
        const ssize_t count = ::pwrite(fd, bytes.data() + offset,
                                       bytes.size() - offset,
                                       static_cast<off_t>(offset));
        if (count < 0) {
            if (errno == EINTR) continue;
            return false;
        }
        if (count == 0) return false;
        offset += static_cast<size_t>(count);
    }
    return true;
}
}

int main() {
    char path[] = "/tmp/peanuts-pfs0-fd-integration-XXXXXX";
    const int fd = ::mkstemp(path);
    assert(fd >= 0);
    ::unlink(path);

    const auto fixture = makePfs0();
    assert(writeAll(fd, fixture));
    const int mutatorFd = ::dup(fd);
    assert(mutatorFd >= 0);

    peanuts::content::FileDescriptorByteSource source(fd);
    assert(source.isValid());
    assert(source.size() == fixture.size());

    // Closing the caller's descriptor must not invalidate the duplicated
    // descriptor source retained by the parser.
    assert(::close(fd) == 0);

    peanuts::content::Pfs0Archive archive;
    const auto parsed = archive.parse(source);
    assert(parsed.ok());
    assert(parsed.entryCount == 1);
    const auto* entry = archive.findEntry("fixture.nca");
    assert(entry != nullptr && entry->offset == 0 && entry->size == 4);

    std::vector<uint8_t> payload{0xFF};
    assert(archive.readEntry(source, "fixture.nca", payload, 16) ==
           peanuts::content::Pfs0Error::None);
    assert((payload == std::vector<uint8_t>{0xA1, 0xB2, 0xC3, 0xD4}));

    std::vector<uint8_t> unchanged{0x55, 0x66};
    assert(archive.readEntry(source, "fixture.nca", unchanged, 3) ==
           peanuts::content::Pfs0Error::FileTooLarge);
    assert((unchanged == std::vector<uint8_t>{0x55, 0x66}));

    // Keep file length constant while replacing one payload byte. The archive
    // must reject the old metadata binding rather than serve mixed-version data.
    const size_t payloadOffset = 0x10 + 0x18 + std::string("fixture.nca").size() + 1;
    const uint8_t changedByte = 0x99;
    assert(::pwrite(mutatorFd, &changedByte, 1,
                    static_cast<off_t>(payloadOffset)) == 1);
    const timespec timestamps[2] = {
        {1700000000, 987654321},
        {1700000000, 987654321}
    };
    assert(::futimens(mutatorFd, timestamps) == 0);
    assert(source.size() == fixture.size());
    assert(!source.isStable());
    unchanged = {0x55, 0x66};
    assert(archive.readEntry(source, "fixture.nca", unchanged, 16) ==
           peanuts::content::Pfs0Error::SourceChanged);
    assert((unchanged == std::vector<uint8_t>{0x55, 0x66}));

    assert(::close(mutatorFd) == 0);
    return 0;
}
