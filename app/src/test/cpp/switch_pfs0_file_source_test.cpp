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
    assert(source.isValid());
    assert(source.isStable());
    assert(source.size() == bytes.size());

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
    assert(!original.isValid());
    assert(moved.isValid());
    assert(moved.readAt(0, byte.data(), 1) && byte[0] == 0xAB);

    TemporaryFile secondFile;
    secondFile.write({0xCD});
    FileDescriptorByteSource replacement(secondFile.fd());
    moved = std::move(replacement);
    assert(!replacement.isValid());
    assert(moved.isValid());
    assert(moved.readAt(0, byte.data(), 1) && byte[0] == 0xCD);
    // Self-move is intentionally not expressed here: -Wself-move is enabled
    // in the regression build. Move assignment itself is exercised above.
}

void testRejectsNonRegularDescriptors() {
    // Random-access PFS0 reads use pread(), which does not work for pipes.
    int pipeFds[2] = {-1, -1};
    assert(::pipe(pipeFds) == 0);
    {
        FileDescriptorByteSource pipeSource(pipeFds[0]);
        assert(!pipeSource.isValid());
        assert(!pipeSource.isStable());
        std::array<uint8_t, 1> output{};
        assert(!pipeSource.readAt(0, output.data(), output.size()));
    }
    ::close(pipeFds[0]);
    ::close(pipeFds[1]);

    // Directories are also seekable descriptors on some systems, but they
    // are not regular byte streams and must not enter the PFS0 parser.
    const int directoryFd = ::open("/tmp", O_RDONLY | O_DIRECTORY);
    assert(directoryFd >= 0);
    {
        FileDescriptorByteSource directorySource(directoryFd);
        assert(!directorySource.isValid());
        assert(!directorySource.isStable());
    }
    ::close(directoryFd);
}

void testSameSizeBackingMutationInvalidatesSource() {
    TemporaryFile file;
    file.write({0x10, 0x20, 0x30, 0x40});
    FileDescriptorByteSource source(file.fd());
    assert(source.isValid());
    assert(source.isStable());
    assert(source.size() == 4);

    // Preserve length while changing content and explicitly advance file
    // timestamps so the regression does not depend on filesystem clock tick.
    const uint8_t replacement = 0xEE;
    assert(::pwrite(file.fd(), &replacement, 1, 1) == 1);
    const timespec timestamps[2] = {
        {1700000000, 123456789},
        {1700000000, 123456789}
    };
    assert(::futimens(file.fd(), timestamps) == 0);

    assert(source.size() == 4);
    assert(!source.isStable());
    std::array<uint8_t, 4> output{};
    assert(!source.readAt(0, output.data(), output.size()));
}

void testTruncatedBackingFileFailsInsteadOfReturningPartialData() {
    TemporaryFile file;
    file.write({1,2,3,4});
    FileDescriptorByteSource source(file.fd());
    assert(source.size() == 4);
    assert(::ftruncate(file.fd(), 2) == 0);
    // The duplicate descriptor must expose the current file length rather
    // than retaining the constructor-time size snapshot.
    assert(source.size() == 2);

    std::array<uint8_t, 4> output{};
    assert(!source.readAt(0, output.data(), output.size()));
    assert(!source.readAt(2, output.data(), 1));
}

} // namespace

int main() {
    testRandomAccessDoesNotChangeSharedFilePosition();
    testOwnsDuplicateAndSupportsEmptyReads();
    testInvalidDescriptorsAndMoveSemantics();
    testRejectsNonRegularDescriptors();
    testSameSizeBackingMutationInvalidatesSource();
    testTruncatedBackingFileFailsInsteadOfReturningPartialData();
    return 0;
}
