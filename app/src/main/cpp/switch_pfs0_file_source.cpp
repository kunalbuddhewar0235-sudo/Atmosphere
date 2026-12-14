#include "switch_pfs0_file_source.h"

#include <cerrno>
#include <limits>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>
#include <utility>

namespace peanuts::content {

namespace {
bool captureStat(int fd, struct stat& metadata) noexcept {
    return fd >= 0 && ::fstat(fd, &metadata) == 0 && metadata.st_size >= 0;
}
}

FileDescriptorByteSource::FileDescriptorByteSource(int fileDescriptor) {
    if (fileDescriptor < 0) return;

    const int duplicate = ::dup(fileDescriptor);
    if (duplicate < 0) return;

    struct stat metadata {};
    if (!captureStat(duplicate, metadata)) {
        ::close(duplicate);
        return;
    }

    fileDescriptor_ = duplicate;
    device_ = static_cast<uint64_t>(metadata.st_dev);
    inode_ = static_cast<uint64_t>(metadata.st_ino);
    sizeSnapshot_ = static_cast<uint64_t>(metadata.st_size);
    modifiedSeconds_ = static_cast<int64_t>(metadata.st_mtim.tv_sec);
    modifiedNanos_ = static_cast<int64_t>(metadata.st_mtim.tv_nsec);
    changedSeconds_ = static_cast<int64_t>(metadata.st_ctim.tv_sec);
    changedNanos_ = static_cast<int64_t>(metadata.st_ctim.tv_nsec);
    hasSnapshot_ = true;
}

FileDescriptorByteSource::~FileDescriptorByteSource() {
    close();
}

bool FileDescriptorByteSource::matchesSnapshot() const noexcept {
    if (fileDescriptor_ < 0 || !hasSnapshot_) return false;
    struct stat metadata {};
    if (!captureStat(fileDescriptor_, metadata)) return false;
    return static_cast<uint64_t>(metadata.st_dev) == device_ &&
           static_cast<uint64_t>(metadata.st_ino) == inode_ &&
           static_cast<uint64_t>(metadata.st_size) == sizeSnapshot_ &&
           static_cast<int64_t>(metadata.st_mtim.tv_sec) == modifiedSeconds_ &&
           static_cast<int64_t>(metadata.st_mtim.tv_nsec) == modifiedNanos_ &&
           static_cast<int64_t>(metadata.st_ctim.tv_sec) == changedSeconds_ &&
           static_cast<int64_t>(metadata.st_ctim.tv_nsec) == changedNanos_;
}

uint64_t FileDescriptorByteSource::size() const {
    return matchesSnapshot() ? sizeSnapshot_ : 0;
}

FileDescriptorByteSource::FileDescriptorByteSource(
    FileDescriptorByteSource&& other) noexcept
    : fileDescriptor_(other.fileDescriptor_),
      device_(other.device_),
      inode_(other.inode_),
      sizeSnapshot_(other.sizeSnapshot_),
      modifiedSeconds_(other.modifiedSeconds_),
      modifiedNanos_(other.modifiedNanos_),
      changedSeconds_(other.changedSeconds_),
      changedNanos_(other.changedNanos_),
      hasSnapshot_(other.hasSnapshot_) {
    other.fileDescriptor_ = -1;
    other.hasSnapshot_ = false;
}

FileDescriptorByteSource& FileDescriptorByteSource::operator=(
    FileDescriptorByteSource&& other) noexcept {
    if (this == &other) return *this;
    close();
    fileDescriptor_ = other.fileDescriptor_;
    device_ = other.device_;
    inode_ = other.inode_;
    sizeSnapshot_ = other.sizeSnapshot_;
    modifiedSeconds_ = other.modifiedSeconds_;
    modifiedNanos_ = other.modifiedNanos_;
    changedSeconds_ = other.changedSeconds_;
    changedNanos_ = other.changedNanos_;
    hasSnapshot_ = other.hasSnapshot_;
    other.fileDescriptor_ = -1;
    other.hasSnapshot_ = false;
    return *this;
}

void FileDescriptorByteSource::close() noexcept {
    if (fileDescriptor_ >= 0) {
        ::close(fileDescriptor_);
        fileDescriptor_ = -1;
    }
    hasSnapshot_ = false;
}

bool FileDescriptorByteSource::readAt(
    uint64_t offset, uint8_t* destination, size_t size) const {
    if (!matchesSnapshot() || (size != 0 && destination == nullptr))
        return false;
    if (size == 0) return offset <= sizeSnapshot_;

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
    // Detect a common same-length overwrite that races the read as well as
    // mutations that happened between separate parser calls.
    return matchesSnapshot();
}

} // namespace peanuts::content
