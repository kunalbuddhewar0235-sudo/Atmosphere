#include "switch_pfs0_file_source.h"

#include <cerrno>
#include <limits>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>
#include <utility>

namespace peanuts::content {

FileDescriptorByteSource::FileDescriptorByteSource(int fileDescriptor) {
    if (fileDescriptor < 0) return;

    const int duplicate = ::dup(fileDescriptor);
    if (duplicate < 0) return;

    struct stat metadata {};
    // readAt() uses pread(), so pipes, sockets and directories are not
    // valid random-access PFS0 sources. Reject them at construction rather
    // than deferring failure until package parsing begins.
    if (::fstat(duplicate, &metadata) != 0 || metadata.st_size < 0 ||
        !S_ISREG(metadata.st_mode)) {
        ::close(duplicate);
        return;
    }

    fileDescriptor_ = duplicate;
    device_ = static_cast<uint64_t>(metadata.st_dev);
    inode_ = static_cast<uint64_t>(metadata.st_ino);
    originalSize_ = static_cast<int64_t>(metadata.st_size);
    modificationSeconds_ = static_cast<int64_t>(metadata.st_mtim.tv_sec);
    modificationNanoseconds_ = static_cast<int64_t>(metadata.st_mtim.tv_nsec);
    changeSeconds_ = static_cast<int64_t>(metadata.st_ctim.tv_sec);
    changeNanoseconds_ = static_cast<int64_t>(metadata.st_ctim.tv_nsec);
}

FileDescriptorByteSource::~FileDescriptorByteSource() {
    close();
}

uint64_t FileDescriptorByteSource::size() const {
    if (fileDescriptor_ < 0) return 0;
    struct stat metadata {};
    if (::fstat(fileDescriptor_, &metadata) != 0 || metadata.st_size < 0)
        return 0;
    return static_cast<uint64_t>(metadata.st_size);
}

bool FileDescriptorByteSource::isStable() const {
    if (fileDescriptor_ < 0 || originalSize_ < 0) return false;
    struct stat metadata {};
    if (::fstat(fileDescriptor_, &metadata) != 0 || metadata.st_size < 0)
        return false;
    return static_cast<uint64_t>(metadata.st_dev) == device_ &&
           static_cast<uint64_t>(metadata.st_ino) == inode_ &&
           static_cast<int64_t>(metadata.st_size) == originalSize_ &&
           static_cast<int64_t>(metadata.st_mtim.tv_sec) == modificationSeconds_ &&
           static_cast<int64_t>(metadata.st_mtim.tv_nsec) == modificationNanoseconds_ &&
           static_cast<int64_t>(metadata.st_ctim.tv_sec) == changeSeconds_ &&
           static_cast<int64_t>(metadata.st_ctim.tv_nsec) == changeNanoseconds_;
}

FileDescriptorByteSource::FileDescriptorByteSource(
    FileDescriptorByteSource&& other) noexcept
    : fileDescriptor_(other.fileDescriptor_),
      device_(other.device_),
      inode_(other.inode_),
      originalSize_(other.originalSize_),
      modificationSeconds_(other.modificationSeconds_),
      modificationNanoseconds_(other.modificationNanoseconds_),
      changeSeconds_(other.changeSeconds_),
      changeNanoseconds_(other.changeNanoseconds_) {
    other.fileDescriptor_ = -1;
    other.originalSize_ = -1;
}

FileDescriptorByteSource& FileDescriptorByteSource::operator=(
    FileDescriptorByteSource&& other) noexcept {
    if (this == &other) return *this;
    close();
    fileDescriptor_ = other.fileDescriptor_;
    device_ = other.device_;
    inode_ = other.inode_;
    originalSize_ = other.originalSize_;
    modificationSeconds_ = other.modificationSeconds_;
    modificationNanoseconds_ = other.modificationNanoseconds_;
    changeSeconds_ = other.changeSeconds_;
    changeNanoseconds_ = other.changeNanoseconds_;
    other.fileDescriptor_ = -1;
    other.originalSize_ = -1;
    return *this;
}

void FileDescriptorByteSource::close() noexcept {
    if (fileDescriptor_ >= 0) {
        ::close(fileDescriptor_);
        fileDescriptor_ = -1;
    }
}

bool FileDescriptorByteSource::readAt(
    uint64_t offset, uint8_t* destination, size_t size) const {
    if (fileDescriptor_ < 0 || (size != 0 && destination == nullptr) ||
        !isStable())
        return false;
    // The version check catches same-size in-place edits as well as truncation
    // or replacement. PFS0 still checks stability between chunks so a writer
    // cannot silently mix bytes from two versions of one NSP.
    if (size == 0) return offset <= static_cast<uint64_t>(originalSize_) && isStable();

    constexpr uint64_t kMaximumOffset =
        static_cast<uint64_t>(std::numeric_limits<off_t>::max());
    if (offset > kMaximumOffset ||
        static_cast<uint64_t>(size - 1) > kMaximumOffset - offset)
        return false;

    size_t completed = 0;
    while (completed < size) {
        const uint64_t currentOffset = offset + completed;
        const ssize_t count = ::pread(
            fileDescriptor_, destination + completed, size - completed,
            static_cast<off_t>(currentOffset));
        if (count < 0) {
            if (errno == EINTR) continue;
            return false;
        }
        if (count == 0) return false;
        completed += static_cast<size_t>(count);
    }
    return isStable();
}

} // namespace peanuts::content
