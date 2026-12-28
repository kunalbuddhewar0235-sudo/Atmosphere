#include "switch_pfs0_file_source.h"

#include <cerrno>
#include <limits>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>
#include <utility>

namespace peanuts::content {

FileDescriptorByteSource::FileDescriptorByteSource(
    int fileDescriptor, uint64_t startOffset, uint64_t rangeLength) {
    if (fileDescriptor < 0) return;

    const int duplicate = ::dup(fileDescriptor);
    if (duplicate < 0) return;

    struct stat metadata {};
    if (::fstat(duplicate, &metadata) != 0 || metadata.st_size < 0 ||
        !S_ISREG(metadata.st_mode)) {
        ::close(duplicate);
        return;
    }

    const uint64_t backingSize = static_cast<uint64_t>(metadata.st_size);
    if (startOffset > backingSize) {
        ::close(duplicate);
        return;
    }
    const uint64_t available = backingSize - startOffset;
    const uint64_t logicalSize =
        rangeLength == static_cast<uint64_t>(-1) ? available : rangeLength;
    if (logicalSize > available) {
        ::close(duplicate);
        return;
    }

    fileDescriptor_ = duplicate;
    device_ = static_cast<uint64_t>(metadata.st_dev);
    inode_ = static_cast<uint64_t>(metadata.st_ino);
    originalSize_ = static_cast<int64_t>(metadata.st_size);
    startOffset_ = startOffset;
    logicalSize_ = logicalSize;
    modificationSeconds_ = static_cast<int64_t>(metadata.st_mtim.tv_sec);
    modificationNanoseconds_ = static_cast<int64_t>(metadata.st_mtim.tv_nsec);
    changeSeconds_ = static_cast<int64_t>(metadata.st_ctim.tv_sec);
    changeNanoseconds_ = static_cast<int64_t>(metadata.st_ctim.tv_nsec);
}

FileDescriptorByteSource::~FileDescriptorByteSource() {
    close();
}

uint64_t FileDescriptorByteSource::size() const {
    return isStable() ? logicalSize_ : 0;
}

bool FileDescriptorByteSource::isStable() const {
    if (fileDescriptor_ < 0 || originalSize_ < 0) return false;
    struct stat metadata {};
    if (::fstat(fileDescriptor_, &metadata) != 0 || metadata.st_size < 0 ||
        !S_ISREG(metadata.st_mode))
        return false;
    const uint64_t backingSize = static_cast<uint64_t>(metadata.st_size);
    return static_cast<uint64_t>(metadata.st_dev) == device_ &&
           static_cast<uint64_t>(metadata.st_ino) == inode_ &&
           static_cast<int64_t>(metadata.st_size) == originalSize_ &&
           startOffset_ <= backingSize &&
           logicalSize_ <= backingSize - startOffset_ &&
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
      startOffset_(other.startOffset_),
      logicalSize_(other.logicalSize_),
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
    startOffset_ = other.startOffset_;
    logicalSize_ = other.logicalSize_;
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
    const uint64_t requested = static_cast<uint64_t>(size);
    if (offset > logicalSize_ || requested > logicalSize_ - offset)
        return false;
    if (size == 0) return isStable();

    // Android AssetFileDescriptor can expose a logical file slice inside a
    // larger backing file. All parser offsets are relative to that slice.
    const uint64_t absoluteOffset = startOffset_ + offset;
    constexpr uint64_t kMaximumOffset =
        static_cast<uint64_t>(std::numeric_limits<off_t>::max());
    if (absoluteOffset > kMaximumOffset ||
        static_cast<uint64_t>(size - 1) > kMaximumOffset - absoluteOffset)
        return false;

    size_t completed = 0;
    while (completed < size) {
        const uint64_t currentOffset = absoluteOffset + completed;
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
