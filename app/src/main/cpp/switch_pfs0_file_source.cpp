#include "switch_pfs0_file_source.h"

#include <cerrno>
#include <limits>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>
#include <utility>

namespace peanuts::content {
namespace {
void captureSnapshot(const struct stat& metadata,
                     uint64_t& device, uint64_t& inode, uint64_t& size,
                     int64_t& modifiedSeconds, int64_t& modifiedNanoseconds,
                     int64_t& changedSeconds, int64_t& changedNanoseconds) {
    device = static_cast<uint64_t>(metadata.st_dev);
    inode = static_cast<uint64_t>(metadata.st_ino);
    size = static_cast<uint64_t>(metadata.st_size);
    modifiedSeconds = static_cast<int64_t>(metadata.st_mtim.tv_sec);
    modifiedNanoseconds = static_cast<int64_t>(metadata.st_mtim.tv_nsec);
    changedSeconds = static_cast<int64_t>(metadata.st_ctim.tv_sec);
    changedNanoseconds = static_cast<int64_t>(metadata.st_ctim.tv_nsec);
}
}

FileDescriptorByteSource::FileDescriptorByteSource(int fileDescriptor) {
    if (fileDescriptor < 0) return;
    const int duplicate = ::dup(fileDescriptor);
    if (duplicate < 0) return;

    struct stat metadata {};
    if (::fstat(duplicate, &metadata) != 0 || metadata.st_size < 0) {
        ::close(duplicate);
        return;
    }

    fileDescriptor_ = duplicate;
    captureSnapshot(metadata, device_, inode_, sizeSnapshot_,
                    modifiedSeconds_, modifiedNanoseconds_,
                    changedSeconds_, changedNanoseconds_);
}

FileDescriptorByteSource::~FileDescriptorByteSource() {
    close();
}

bool FileDescriptorByteSource::snapshotMatches() const {
    if (fileDescriptor_ < 0) return false;
    struct stat metadata {};
    if (::fstat(fileDescriptor_, &metadata) != 0 || metadata.st_size < 0)
        return false;

    uint64_t device = 0, inode = 0, size = 0;
    int64_t modifiedSeconds = 0, modifiedNanoseconds = 0;
    int64_t changedSeconds = 0, changedNanoseconds = 0;
    captureSnapshot(metadata, device, inode, size,
                    modifiedSeconds, modifiedNanoseconds,
                    changedSeconds, changedNanoseconds);
    return device == device_ && inode == inode_ && size == sizeSnapshot_ &&
           modifiedSeconds == modifiedSeconds_ &&
           modifiedNanoseconds == modifiedNanoseconds_ &&
           changedSeconds == changedSeconds_ &&
           changedNanoseconds == changedNanoseconds_;
}

uint64_t FileDescriptorByteSource::size() const {
    return snapshotMatches() ? sizeSnapshot_ : 0;
}

FileDescriptorByteSource::FileDescriptorByteSource(
    FileDescriptorByteSource&& other) noexcept
    : fileDescriptor_(std::exchange(other.fileDescriptor_, -1)),
      device_(other.device_),
      inode_(other.inode_),
      sizeSnapshot_(other.sizeSnapshot_),
      modifiedSeconds_(other.modifiedSeconds_),
      modifiedNanoseconds_(other.modifiedNanoseconds_),
      changedSeconds_(other.changedSeconds_),
      changedNanoseconds_(other.changedNanoseconds_) {
    other.device_ = other.inode_ = other.sizeSnapshot_ = 0;
    other.modifiedSeconds_ = other.modifiedNanoseconds_ = 0;
    other.changedSeconds_ = other.changedNanoseconds_ = 0;
}

FileDescriptorByteSource& FileDescriptorByteSource::operator=(
    FileDescriptorByteSource&& other) noexcept {
    if (this == &other) return *this;
    close();
    fileDescriptor_ = std::exchange(other.fileDescriptor_, -1);
    device_ = other.device_;
    inode_ = other.inode_;
    sizeSnapshot_ = other.sizeSnapshot_;
    modifiedSeconds_ = other.modifiedSeconds_;
    modifiedNanoseconds_ = other.modifiedNanoseconds_;
    changedSeconds_ = other.changedSeconds_;
    changedNanoseconds_ = other.changedNanoseconds_;
    other.device_ = other.inode_ = other.sizeSnapshot_ = 0;
    other.modifiedSeconds_ = other.modifiedNanoseconds_ = 0;
    other.changedSeconds_ = other.changedNanoseconds_ = 0;
    return *this;
}

void FileDescriptorByteSource::close() noexcept {
    if (fileDescriptor_ >= 0) {
        ::close(fileDescriptor_);
        fileDescriptor_ = -1;
    }
    device_ = inode_ = sizeSnapshot_ = 0;
    modifiedSeconds_ = modifiedNanoseconds_ = 0;
    changedSeconds_ = changedNanoseconds_ = 0;
}

bool FileDescriptorByteSource::readAt(
    uint64_t offset, uint8_t* destination, size_t size) const {
    if (!snapshotMatches() || (size != 0 && destination == nullptr))
        return false;
    if (offset > sizeSnapshot_ ||
        static_cast<uint64_t>(size) > sizeSnapshot_ - offset)
        return false;
    if (size == 0) return true;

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
    // Detect typical same-size rewrites as well as truncation/extension.
    // Timestamp granularity is filesystem-dependent: immutability remains
    // a caller contract and this snapshot is not a cryptographic digest.
    return snapshotMatches();
}

} // namespace peanuts::content
