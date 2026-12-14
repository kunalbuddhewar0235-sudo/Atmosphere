#include "switch_pfs0_file_source.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <fcntl.h>
#include <string>
#include <sys/stat.h>
#include <unistd.h>
#include <utility>
#include <vector>

using peanuts::content::FileDescriptorByteSource;

namespace {
class TemporaryFile {
public:
    TemporaryFile() {
        char path[] = "/tmp/peanuts-pfs0-source-XXXXXX";
        fd_ = ::mkstemp(path);
        assert(fd_ >= 0);
        ::unlink(path);
    }
    ~TemporaryFile() { if (fd_ >= 0) ::close(fd_); }
    int fd() const { return fd_; }
    void closeOriginal() {
        if (fd_ >= 0) {
            ::close(fd_);
            fd_ = -1;
        }
    }
    void write(const std::vector<uint8_t>& bytes) {
        size_t done = 0;
        while (done < bytes.size()) {
            const ssize_t count = ::pwrite(fd_, bytes.data() + done,
                                           bytes.size() - done,
                                           static_cast<off_t>(done));
            assert(count > 0);
            done += static_cast<size_t>(count);
        }
    }
private:
    int fd_ = -1;
};

void testRandomAccessDoesNotChangeSharedFilePosition() {
    TemporaryFile file;
    const std::vector<uint8_t> bytes{0,1,2,3,4,5,6,7};
    file.write(bytes);
    assert(::lseek(file.fd(), 3, SEEK_SET) == 3);
    FileDescriptorByteSource source(file.fd());
    assert(source.isValid() && source.size() == bytes.size());

    std::array<uint8_t, 3> output{};
    assert(source.readAt(4, output.data(), output.size()));
    assert((output == std::array<uint8_t, 3>{4,5,6}));
    assert(::lseek(file.fd(), 0, SEEK_CUR) == 3);
    assert(source.readAt(0, output.data(), 2));
    assert(output[0] == 0 && output[1] == 1);
    assert(::lseek(file.fd(), 0, SEEK_CUR) == 3);
}

void testOwnsDuplicateAndSupportsEmptyReads() {
    TemporaryFile file;
    file.write({9,8,7});
    FileDescriptorByteSource source(file.fd());
    assert(source.isValid());
    file.closeOriginal();

    std::array<uint8_t, 3> output{};
    assert(source.readAt(0, output.data(), output.size()));
    assert((output == std::array<uint8_t, 3>{9,8,7}));
    assert(source.readAt(3, nullptr, 0));
    assert(!source.readAt(3, output.data(), 1));
    assert(!source.readAt(0, nullptr, 1));
}

void testInvalidDescriptorsAndMoveSemantics() {
    FileDescriptorByteSource invalid(-1);
    assert(!invalid.isValid());
    std::array<uint8_t, 1> byte{};
    assert(!invalid.readAt(0, byte.data(), 1));

    TemporaryFile file;
    file.write({0xAB});
    FileDescriptorByteSource original(file.fd());
    assert(original.isValid());
    FileDescriptorByteSource moved(std::move(original));
    assert(!original.isValid() && moved.isValid());
    assert(moved.readAt(0, byte.data(), 1) && byte[0] == 0xAB);

    TemporaryFile secondFile;
    secondFile.write({0xCD});
    FileDescriptorByteSource replacement(secondFile.fd());
    moved = std::move(replacement);
    assert(!replacement.isValid() && moved.isValid());
    assert(moved.readAt(0, byte.data(), 1) && byte[0] == 0xCD);
}

void testTruncatedBackingFileFailsInsteadOfReturningPartialData() {
    TemporaryFile file;
    file.write({1,2,3,4});
    FileDescriptorByteSource source(file.fd());
    assert(source.size() == 4);
    assert(::ftruncate(file.fd(), 2) == 0);
    assert(!source.isValid() && source.size() == 0);

    std::array<uint8_t, 4> output{};
    assert(!source.readAt(0, output.data(), output.size()));
    assert(!source.readAt(2, output.data(), 1));
}

void testSameSizeRewriteInvalidatesTheSourceSnapshot() {
    TemporaryFile file;
    file.write({0x10, 0x20, 0x30, 0x40});
    FileDescriptorByteSource source(file.fd());
    assert(source.isValid() && source.size() == 4);

    const uint8_t replacement[] = {0xAA, 0xBB, 0xCC, 0xDD};
    assert(::pwrite(file.fd(), replacement, sizeof(replacement), 0) ==
           static_cast<ssize_t>(sizeof(replacement)));

    // The length remains identical; metadata change invalidates the old source.
    assert(!source.isValid() && source.size() == 0);
    std::array<uint8_t, 4> output{};
    assert(!source.readAt(0, output.data(), output.size()));
}
}

int main() {
    testRandomAccessDoesNotChangeSharedFilePosition();
    testOwnsDuplicateAndSupportsEmptyReads();
    testInvalidDescriptorsAndMoveSemantics();
    testTruncatedBackingFileFailsInsteadOfReturningPartialData();
    testSameSizeRewriteInvalidatesTheSourceSnapshot();
    return 0;
}
